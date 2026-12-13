//! The host mute reaches a backend as silence while the guest's frames keep
//! being consumed. Its own process: the flag is global.

use std::sync::{Arc, Mutex};

use iris_audio::{
    Audio, Backend, DeviceFormat, Error, OutputConfig, OutputRequest, Render, RenderInfo, StreamHandle, set_muted,
};

/// A backend that keeps the renderer and lets the test play the device.
struct Hold(Arc<Mutex<Option<Box<dyn Render>>>>);

struct Handle;
impl StreamHandle for Handle {
    fn device(&self) -> String { "test".into() }
}

impl Backend for Hold {
    fn name(&self) -> &'static str { "hold" }

    fn open_output(&self, _: &OutputRequest, mut render: Box<dyn Render>) -> Result<Box<dyn StreamHandle>, Error> {
        render.configure(DeviceFormat { rate: 48000, channels: 2 });
        *self.0.lock().unwrap() = Some(render);
        Ok(Box::new(Handle))
    }
}

#[test]
fn mute_silences_the_backend_and_the_guest_keeps_playing() {
    let device = Arc::new(Mutex::new(None));
    let audio = Audio::with_backend(Arc::new(Hold(device.clone())));
    let cfg = OutputConfig { rate: 48000, channels: 2, prebuffer: std::time::Duration::ZERO, ..Default::default() };
    let mut out = audio.open_output(cfg).unwrap();
    let mut device = device.lock().unwrap();
    let render = device.as_mut().unwrap();
    let info = RenderInfo::default();
    let mut buf = [0.0f32; 64];
    let mut play = |out: &mut iris_audio::Output, buf: &mut [f32]| {
        out.write(&[0.5f32; 64]);
        render.render(buf, &info);
        buf.iter().any(|&s| s != 0.0)
    };

    assert!(play(&mut out, &mut buf), "sound before the mute");
    let played = out.stats().played;

    set_muted(true);
    assert!(!play(&mut out, &mut buf), "silence while muted");
    assert!(out.stats().played > played, "the guest's frames are still consumed while muted");

    set_muted(false);
    assert!(play(&mut out, &mut buf), "sound after the mute");
}
