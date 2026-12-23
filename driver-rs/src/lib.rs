use tympan_aspl::{DeviceSpec, Driver, IoBuffer, RealtimeContext, StreamFormat, StreamSpec};

struct Toneform;

impl Driver for Toneform {
    const NAME: &'static str = "Toneform";
    const MANUFACTURER: &'static str = "Toneform Audio";
    const VERSION: &'static str = "1.0.4";

    fn new() -> Self {
        Self
    }

    fn device(&self) -> DeviceSpec {
        let format = StreamFormat::float32(48_000.0, 2);
        DeviceSpec::new(
            "com.toneform.audio.driver.device",
            "Toneform",
            Self::MANUFACTURER,
        )
        .with_sample_rate(48_000.0)
        .with_input(StreamSpec::input(format))
        .with_output(StreamSpec::output(format))
        .with_output_volume_control()
        // Leave enough history for asynchronous HAL input/output cycles.
        .with_input_delay_frames(2048)
    }

    fn process_io(&mut self, _rt: &RealtimeContext, buffer: &mut IoBuffer<'_>) {
        for (output, input) in buffer.output.iter_mut().zip(buffer.input.iter().copied()) {
            *output = input;
        }
    }
}

tympan_aspl::plugin_entry!(Toneform, Toneform_Create);
