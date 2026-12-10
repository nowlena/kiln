//! The sound device (D124): cpal, opened on a thread of its own, which
//! reopens it when it fails and retries each second when there is none.
//!
//! The mixer moves into cpal's callback when a stream opens and comes
//! back (through [`Holder`]'s `Drop`) when the stream closes, so sounds
//! loaded while playing survive a device change. While there is no
//! stream it waits in `parked`, where the game's frames drain its rings
//! ([`Mixer::idle`]).

use crate::command::Shared;
use crate::mixer::Mixer;
use crate::resample::Resampler;
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::Duration;

/// Where the mixer waits while no stream has it.
pub(crate) type Parked = Arc<Mutex<Option<Box<Mixer>>>>;

/// The device thread. Dropping it closes the device.
#[derive(Debug)]
pub(crate) struct Device {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Device {
    pub(crate) fn start(parked: Parked, shared: Arc<Shared>) -> Device {
        let stop = Arc::new(AtomicBool::new(false));
        let s = stop.clone();
        let thread = std::thread::Builder::new()
            .name("audio device".into())
            .spawn(move || run(&parked, &shared, &s))
            .ok();
        Device { stop, thread }
    }
}

impl Drop for Device {
    fn drop(&mut self) {
        self.stop.store(true, Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// Waits `d`, or less if asked to stop.
fn nap(stop: &AtomicBool, d: Duration) {
    let step = Duration::from_millis(20);
    let mut left = d;
    while !stop.load(Relaxed) && !left.is_zero() {
        let s = step.min(left);
        std::thread::sleep(s);
        left -= s;
    }
}

fn run(parked: &Parked, shared: &Arc<Shared>, stop: &AtomicBool) {
    let _scope = kiln_alloc::enter(kiln_alloc::Scope::Audio);
    let mut said = false;
    while !stop.load(Relaxed) {
        let failed = Arc::new(AtomicBool::new(false));
        match open(parked, shared, &failed) {
            Ok(stream) => {
                said = false;
                shared.device.store(1, Relaxed);
                while !stop.load(Relaxed) && !failed.load(Relaxed) {
                    std::thread::sleep(Duration::from_millis(20));
                }
                // Closing the stream hands the mixer back.
                drop(stream);
                shared.device.store(0, Relaxed);
                if failed.load(Relaxed) {
                    shared.device_errors.fetch_add(1, Relaxed);
                    eprintln!("kiln: the sound device stopped; reopening");
                    continue;
                }
            }
            Err(e) => {
                if !said {
                    eprintln!("kiln: no sound ({e}); running silently, retrying each second");
                    said = true;
                }
            }
        }
        nap(stop, Duration::from_secs(1));
    }
}

/// Moves the mixer into a callback and back out when cpal drops it.
struct Holder {
    out: Option<Output>,
    parked: Parked,
}

impl Drop for Holder {
    fn drop(&mut self) {
        if let Some(o) = self.out.take() {
            *self.parked.lock().unwrap_or_else(PoisonError::into_inner) = Some(o.mixer);
        }
    }
}

/// The callback's state: the mixer and what the device needs beyond a
/// 48 kHz stereo mix.
struct Output {
    mixer: Box<Mixer>,
    channels: usize,
    resampler: Option<Resampler>,
    /// Stereo frames, for a device that isn't 48 kHz stereo `f32`.
    stereo: Vec<f32>,
    shared: Arc<Shared>,
}

const PIECE: usize = 512;

impl Output {
    /// One callback: `data` holds `channels` samples a frame.
    fn fill<T: Copy>(&mut self, data: &mut [T], conv: impl Fn(f32) -> T) {
        let mut now = Some(kiln_trace::now());
        self.shared.callbacks.fetch_add(1, Relaxed);
        let ch = self.channels.max(1);
        let frames = data.len() / ch;
        let mut done = 0;
        while done < frames {
            let k = (frames - done).min(PIECE);
            let st = &mut self.stereo[..k * 2];
            match &mut self.resampler {
                Some(r) => r.process(st, &mut self.mixer, now.take()),
                None => self.mixer.mix(st, now.take()),
            }
            let dst = &mut data[done * ch..(done + k) * ch];
            for (d, s) in dst.chunks_exact_mut(ch).zip(st.as_chunks::<2>().0) {
                if ch == 1 {
                    d[0] = conv((s[0] + s[1]) * 0.5);
                } else {
                    d[0] = conv(s[0]);
                    d[1] = conv(s[1]);
                    for x in &mut d[2..] {
                        *x = conv(0.0);
                    }
                }
            }
            done += k;
        }
    }

    /// The usual case: 48 kHz stereo `f32`, mixed straight into cpal's
    /// buffer.
    fn fill_f32(&mut self, data: &mut [f32]) {
        if self.channels == 2 && self.resampler.is_none() {
            self.shared.callbacks.fetch_add(1, Relaxed);
            self.mixer.mix(data, Some(kiln_trace::now()));
        } else {
            self.fill(data, |x| x);
        }
    }
}

/// Linux: whether ALSA has anything to open. Asking it when it has
/// nothing (WSL, CI) prints a screen of errors on every try, so the
/// thread checks the files first: a sound card, or a config that routes
/// the default device elsewhere (PulseAudio, PipeWire).
#[cfg(target_os = "linux")]
fn nothing_to_open() -> bool {
    let cards = std::fs::read_to_string("/proc/asound/cards").unwrap_or_default();
    let has_card = !cards.trim().is_empty() && !cards.contains("no soundcards");
    let routed = [
        "/etc/asound.conf",
        "/etc/alsa/conf.d",
        "/usr/share/alsa/alsa.conf.d",
    ]
    .iter()
    .any(|p| std::path::Path::new(p).exists())
        || std::env::var_os("HOME")
            .is_some_and(|h| std::path::Path::new(&h).join(".asoundrc").exists());
    !has_card && !routed
}

#[cfg(not(target_os = "linux"))]
fn nothing_to_open() -> bool {
    false
}

fn open(
    parked: &Parked,
    shared: &Arc<Shared>,
    failed: &Arc<AtomicBool>,
) -> Result<cpal::Stream, String> {
    if nothing_to_open() {
        return Err("no sound card".into());
    }
    let host = cpal::default_host();
    let device = host.default_output_device().ok_or("no output device")?;
    let default = device.default_output_config().map_err(|e| e.to_string())?;
    let channels = default.channels();
    let format = default.sample_format();
    // 48 kHz first: the OS converts if the device runs at another rate
    // (D124). Then the device's own, converted here (D127).
    let mut last = String::new();
    for rate in [kiln_format::sound::MIX_RATE, default.sample_rate()] {
        let Some(mixer) = parked.lock().unwrap_or_else(PoisonError::into_inner).take() else {
            return Err("the mixer is elsewhere".into());
        };
        let holder = Holder {
            out: Some(Output {
                mixer,
                channels: usize::from(channels),
                resampler: (rate != kiln_format::sound::MIX_RATE).then(|| Resampler::new(rate)),
                stereo: vec![0.0; PIECE * 2],
                shared: shared.clone(),
            }),
            parked: parked.clone(),
        };
        let config = cpal::StreamConfig {
            channels,
            sample_rate: rate,
            buffer_size: cpal::BufferSize::Default,
        };
        let f = failed.clone();
        let on_error = move |_e: cpal::Error| f.store(true, Relaxed);
        let built = match format {
            cpal::SampleFormat::F32 => {
                let mut h = holder;
                device.build_output_stream(
                    config,
                    move |d: &mut [f32], _: &cpal::OutputCallbackInfo| {
                        if let Some(o) = &mut h.out {
                            o.fill_f32(d);
                        }
                    },
                    on_error,
                    None,
                )
            }
            cpal::SampleFormat::I16 => {
                let mut h = holder;
                device.build_output_stream(
                    config,
                    move |d: &mut [i16], _: &cpal::OutputCallbackInfo| {
                        if let Some(o) = &mut h.out {
                            #[allow(clippy::cast_possible_truncation, reason = "clamped")]
                            o.fill(d, |x| (x.clamp(-1.0, 1.0) * 32767.0) as i16);
                        }
                    },
                    on_error,
                    None,
                )
            }
            other => {
                drop(holder);
                return Err(format!("the device wants {other:?} samples"));
            }
        };
        match built {
            Ok(stream) => {
                stream.play().map_err(|e| e.to_string())?;
                shared.device_rate.store(rate, Relaxed);
                shared.device_channels.store(u32::from(channels), Relaxed);
                return Ok(stream);
            }
            // The callback (and the mixer) came back with the error.
            Err(e) => last = e.to_string(),
        }
    }
    Err(last)
}
