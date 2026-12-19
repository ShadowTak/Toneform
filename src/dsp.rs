use std::sync::atomic::{AtomicU32, Ordering};

pub static GAINS: [AtomicU32; 10] = [const { AtomicU32::new(0.0f32.to_bits()) }; 10];
pub static MIC_GAINS: [AtomicU32; 3] = [const { AtomicU32::new(0.0f32.to_bits()) }; 3];
const FREQUENCIES: [f32; 10] = [32.0, 64.0, 125.0, 250.0, 500.0, 1_000.0, 2_000.0, 4_000.0, 8_000.0, 16_000.0];
const VOICE_FREQUENCIES: [f32; 3] = [140.0, 1_000.0, 6_000.0];

#[derive(Clone, Copy, Default)]
struct Biquad { b0: f32, b1: f32, b2: f32, a1: f32, a2: f32, z1: f32, z2: f32 }

impl Biquad {
    fn peaking(rate: f32, frequency: f32, gain: f32) -> Self {
        let frequency = frequency.min(rate * 0.48);
        let a = 10.0f32.powf(gain.clamp(-24.0, 24.0) / 40.0);
        let omega = std::f32::consts::TAU * frequency / rate;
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
        let output = self.b0 * sample + self.z1;
        self.z1 = self.b1 * sample - self.a1 * output + self.z2;
        self.z2 = self.b2 * sample - self.a2 * output;
        output
    }
}

pub struct Equalizer { rate: f32, filters: [[Biquad; 10]; 2], gains: [u32; 10], limiter_gain: f32 }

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
            frame[0] = self.filters[0][index].run(frame[0]);
            frame[1] = self.filters[1][index].run(frame[1]);
        }
        for sample in &mut frame { *sample /= (1.0 + *sample * *sample).sqrt(); }
        frame
    }
}

impl Equalizer {
    pub fn new(rate: f32) -> Self {
        Self { rate, filters: [[Biquad::default(); 10]; 2], gains: [u32::MAX; 10], limiter_gain: 1.0 }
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
            frame[0] = self.filters[0][index].run(frame[0]);
            frame[1] = self.filters[1][index].run(frame[1]);
        }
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
}
