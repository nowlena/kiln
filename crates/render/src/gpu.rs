//! The GPU: instance, adapter, device and queue.

use crate::RenderError;
use crate::surface::{Surface, SurfaceSettings};
use kiln_alloc::Scope;
use std::fmt;
use std::future::Future;
use std::pin::pin;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Wake};
use wgpu::rwh::{HasDisplayHandle, HasWindowHandle};

/// What kind of GPU an adapter is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeviceType {
    /// A graphics card.
    Discrete,
    /// A GPU built into the CPU.
    Integrated,
    /// A software renderer running on the CPU (llvmpipe, WARP).
    Cpu,
    /// A GPU shared through a virtual machine.
    Virtual,
    /// The driver didn't say.
    Other,
}

/// Which GPU kiln is running on, for logs and the overlay.
#[derive(Clone, Debug)]
pub struct GpuInfo {
    /// The adapter's name, e.g. "NVIDIA GeForce RTX 5070 Ti".
    pub name: String,
    /// The graphics API underneath: "Vulkan", "DX12", "Metal" or "GL".
    pub backend: &'static str,
    /// What kind of GPU it is.
    pub device_type: DeviceType,
    /// The driver's own description, often its version.
    pub driver: String,
}

impl fmt::Display for GpuInfo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} ({}, {:?}", self.name, self.backend, self.device_type)?;
        if !self.driver.is_empty() {
            write!(f, ", driver {}", self.driver)?;
        }
        f.write_str(")")
    }
}

/// The GPU: everything needed to create GPU objects and submit work.
///
/// Create one per program, with [`Gpu::headless`] (tests, tools) or
/// [`Gpu::with_window`] (a game). Everything else in this crate borrows it.
///
/// The graphics API and GPU are chosen by wgpu, preferring a fast GPU. To
/// override, set environment variables before starting:
/// - `WGPU_BACKEND=vulkan` (or `dx12`, `gl`, `metal`);
/// - `WGPU_ADAPTER_NAME=nvidia`: the first GPU whose name contains this;
/// - `WGPU_POWER_PREF=low`: prefer the power-saving GPU.
pub struct Gpu {
    pub(crate) instance: wgpu::Instance,
    pub(crate) adapter: wgpu::Adapter,
    pub(crate) device: wgpu::Device,
    pub(crate) queue: wgpu::Queue,
    /// Staging belts for uploads (D37), lent out one per
    /// [`crate::FrameEncoder`] and given back when it is submitted. A belt
    /// serves one encoder at a time (frames built on two threads at once
    /// would otherwise reuse each other's staging buffers too early), so
    /// there is one per frame being built at the same moment: usually one.
    pub(crate) belts: Mutex<Vec<wgpu::util::StagingBelt>>,
    /// Numbers frames ([`crate::FrameEncoder`]), so renderers know when a
    /// new frame starts.
    pub(crate) frames: AtomicU64,
    /// The device has `TIMESTAMP_QUERY` (D41).
    pub(crate) timestamps: bool,
    /// The device has `INDIRECT_FIRST_INSTANCE` (D74, D85).
    pub(crate) first_instance: bool,
    /// The device samples textures through bindless arrays (D103).
    pub(crate) bindless: bool,
    /// The device has `TEXTURE_COMPRESSION_BC` (D103).
    pub(crate) bc: bool,
    /// The most views the bindless array may hold.
    pub(crate) max_textures: u32,
    /// Tells this device from the one before a loss: textures made for
    /// an old one are dropped (D102).
    pub(crate) id: u64,
    /// Set by wgpu's device-lost callback, from whatever thread noticed.
    lost: Arc<AtomicBool>,
    info: GpuInfo,
}

/// The staging belt's chunk size: bigger than any one frame's upload of a
/// typical overlay (25,000 instances are 800 KB). Bigger uploads get a
/// dedicated buffer, which the belt then keeps and reuses.
pub(crate) const BELT_CHUNK: u64 = 1 << 20;

impl fmt::Debug for Gpu {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Gpu")
            .field("info", &self.info)
            .finish_non_exhaustive()
    }
}

impl Gpu {
    /// Opens a GPU with no window, for offscreen rendering (tests, tools,
    /// benchmarks).
    ///
    /// If no hardware GPU is found it accepts a software one (llvmpipe on
    /// Linux, WARP on Windows), so tests run on machines without a GPU;
    /// but not when `WGPU_ADAPTER_NAME` names one that isn't there (a typo
    /// would otherwise benchmark the software GPU without a word, R8).
    ///
    /// # Errors
    /// [`RenderError::NoGpu`] if there is no usable GPU at all or none
    /// matches `WGPU_ADAPTER_NAME`, or [`RenderError::Device`] if it can't
    /// be opened.
    pub fn headless() -> Result<Gpu, RenderError> {
        let _scope = kiln_alloc::enter(Scope::Renderer);
        let instance =
            wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle_from_env());
        let named = std::env::var_os("WGPU_ADAPTER_NAME");
        let adapter = match choose_adapter(&instance, None) {
            Ok(a) => a,
            Err(e) if !software_fallback_allowed(named.as_deref()) => return Err(e),
            // No hardware GPU: try the software fallback.
            Err(_) => block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
                force_fallback_adapter: true,
                ..Default::default()
            }))
            .map_err(|e| RenderError::NoGpu(e.to_string()))?,
        };
        Gpu::open(instance, adapter)
    }

    /// Opens the GPU that can show pictures in `window`, and the window's
    /// [`Surface`].
    ///
    /// `window` is anything that can hand over the OS's window and display
    /// handles (winit's `Arc<Window>` can). The surface keeps a clone, so
    /// it can recreate itself if the OS takes it away. `width` and `height`
    /// are the window's inner size in physical pixels.
    ///
    /// # Errors
    /// If no GPU can draw to this window, or the device or surface can't be
    /// created.
    pub fn with_window<W>(
        window: W,
        width: u32,
        height: u32,
        settings: SurfaceSettings,
    ) -> Result<(Gpu, Surface), RenderError>
    where
        W: HasWindowHandle + HasDisplayHandle + Clone + fmt::Debug + Send + Sync + 'static,
    {
        let _scope = kiln_alloc::enter(Scope::Renderer);
        // OpenGL needs to know the display (X11 or Wayland) up front.
        let instance = wgpu::Instance::new(
            wgpu::InstanceDescriptor::new_with_display_handle_from_env(Box::new(window.clone())),
        );
        let make_surface = Box::new(move |instance: &wgpu::Instance| {
            instance
                .create_surface(window.clone())
                .map_err(|e| RenderError::Surface(e.to_string()))
        });
        let raw = make_surface(&instance)?;
        let adapter = choose_adapter(&instance, Some(&raw))?;
        let gpu = Gpu::open(instance, adapter)?;
        let surface = Surface::new(&gpu, raw, make_surface, width, height, settings)?;
        Ok((gpu, surface))
    }

    fn open(instance: wgpu::Instance, adapter: wgpu::Adapter) -> Result<Gpu, RenderError> {
        // GPU timing where the GPU supports it (D41), and indirect draws
        // that start at any instance (D74), unless a test asked to go
        // without (D85); everything else is core WebGPU.
        // Textures (D103): block compression, and the bindless array
        // indexed per material (non-uniformly).
        let mut wanted = wgpu::Features::TIMESTAMP_QUERY
            | wgpu::Features::TEXTURE_COMPRESSION_BC
            | wgpu::Features::TEXTURE_BINDING_ARRAY
            | wgpu::Features::SAMPLED_TEXTURE_AND_STORAGE_BUFFER_ARRAY_NON_UNIFORM_INDEXING;
        if std::env::var_os("KILN_NO_FIRST_INSTANCE").is_none_or(|v| v == "0") {
            wanted |= wgpu::Features::INDIRECT_FIRST_INSTANCE;
        }
        let features = adapter.features() & wanted;
        let (device, queue) = block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("kiln"),
            required_features: features,
            // Everything the GPU can do: later phases need more than the
            // defaults (storage buffers, bigger textures).
            required_limits: adapter.limits(),
            ..Default::default()
        }))
        .map_err(|e| RenderError::Device(e.to_string()))?;
        let info = info_of(&adapter.get_info());
        let limits = device.limits();
        let bindless = features.contains(
            wgpu::Features::TEXTURE_BINDING_ARRAY
                | wgpu::Features::SAMPLED_TEXTURE_AND_STORAGE_BUFFER_ARRAY_NON_UNIFORM_INDEXING,
        ) && limits.max_binding_array_elements_per_shader_stage >= 4096
            && limits.max_binding_array_sampler_elements_per_shader_stage
                >= crate::textures::SAMPLER_COUNT;
        let belts = Mutex::new(Vec::with_capacity(4));
        // D46: a lost device only sets a flag; the frame loop checks it
        // before touching the GPU and rebuilds everything.
        let lost = Arc::new(AtomicBool::new(false));
        let flag = lost.clone();
        device.set_device_lost_callback(move |_reason, _message| flag.store(true, Relaxed));
        device.on_uncaptured_error(Arc::new(|e: wgpu::Error| uncaptured_error(&e)));
        Ok(Gpu {
            instance,
            adapter,
            device,
            queue,
            belts,
            frames: AtomicU64::new(0),
            timestamps: features.contains(wgpu::Features::TIMESTAMP_QUERY),
            first_instance: features.contains(wgpu::Features::INDIRECT_FIRST_INSTANCE),
            bindless,
            bc: features.contains(wgpu::Features::TEXTURE_COMPRESSION_BC),
            max_textures: limits.max_binding_array_elements_per_shader_stage,
            id: {
                static NEXT_ID: AtomicU64 = AtomicU64::new(1);
                NEXT_ID.fetch_add(1, Relaxed)
            },
            lost,
            info,
        })
    }

    /// True once the GPU device is lost: the driver crashed or was updated,
    /// the GPU was reset or removed, or [`simulate_loss`](Gpu::simulate_loss)
    /// was called. Nothing made from this `Gpu` works any more: drop every
    /// GPU object, then the `Gpu` (after its window's [`Surface`]), and open
    /// a new one (D46). `kiln-platform` does this by itself.
    #[must_use]
    pub fn is_lost(&self) -> bool {
        self.lost.load(Relaxed)
    }

    /// Destroys the device as a driver crash would, to test recovery.
    /// [`is_lost`](Gpu::is_lost) is true when this returns.
    pub fn simulate_loss(&self) {
        let _scope = kiln_alloc::enter(Scope::Renderer);
        self.device.destroy();
        // wgpu calls the lost-device callback for a destroyed device only
        // once its queue is empty, at a poll; a real loss calls it at once.
        // Without this wait, a loss after a submit would go unnoticed until
        // something else polled, and nothing does while no frame draws.
        let _ = self.device.poll(wgpu::PollType::wait_indefinitely());
        let _ = self.device.poll(wgpu::PollType::Poll);
    }

    /// Which GPU this is.
    #[must_use]
    pub fn info(&self) -> &GpuInfo {
        &self.info
    }

    /// Whether this GPU can time its own work (timestamp queries, D41). A
    /// [`GpuTimer`](crate::GpuTimer) does nothing without it.
    #[must_use]
    pub fn can_time_gpu(&self) -> bool {
        self.timestamps
    }

    /// Waits until the GPU has finished all submitted work.
    pub fn wait_idle(&self) {
        let _scope = kiln_alloc::enter(Scope::Renderer);
        // An error here means the device is lost; there is nothing left to
        // wait for.
        let _ = self.device.poll(wgpu::PollType::wait_indefinitely());
    }
}

/// What wgpu calls for an error nothing caught (D46). Errors from a lost
/// device never get here. What does is a bug in kiln (a validation error):
/// it panics in debug builds and tests, so it is found and fixed. A
/// player's release build reports the first few on stderr and carries on:
/// a wrong picture beats a crash.
fn uncaptured_error(e: &wgpu::Error) {
    /// Errors reported so far, and how many to report.
    static REPORTED: AtomicU32 = AtomicU32::new(0);
    const REPORT: u32 = 10;
    if cfg!(debug_assertions) {
        panic!("wgpu error (a bug in kiln): {e}");
    }
    let n = REPORTED.fetch_add(1, Relaxed);
    if n < REPORT {
        eprintln!("kiln: wgpu error (a bug in kiln), carrying on: {e}");
    } else if n == REPORT {
        eprintln!("kiln: wgpu errors: no more will be reported");
    }
}

/// `WGPU_ADAPTER_NAME` if set, otherwise wgpu's choice, preferring a fast
/// GPU unless `WGPU_POWER_PREF` says otherwise.
/// Whether [`Gpu::headless`] may fall back to a software GPU: only when
/// no adapter was asked for by name (D90, R8).
fn software_fallback_allowed(adapter_name: Option<&std::ffi::OsStr>) -> bool {
    adapter_name.is_none()
}

fn choose_adapter(
    instance: &wgpu::Instance,
    surface: Option<&wgpu::Surface<'_>>,
) -> Result<wgpu::Adapter, RenderError> {
    if let Ok(wanted) = std::env::var("WGPU_ADAPTER_NAME") {
        let wanted = wanted.to_lowercase();
        let adapters = block_on(instance.enumerate_adapters(wgpu::Backends::all()));
        let mut names = Vec::new();
        for adapter in adapters {
            let info = adapter.get_info();
            if surface.is_some_and(|s| !adapter.is_surface_supported(s)) {
                continue;
            }
            if info.name.to_lowercase().contains(&wanted) {
                return Ok(adapter);
            }
            names.push(info.name);
        }
        return Err(RenderError::NoGpu(format!(
            "WGPU_ADAPTER_NAME={wanted} matches none of: {}",
            names.join(", ")
        )));
    }
    block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
        power_preference:
            wgpu::PowerPreference::from_env().unwrap_or(wgpu::PowerPreference::HighPerformance),
        compatible_surface: surface,
        ..Default::default()
    }))
    .map_err(|e| RenderError::NoGpu(e.to_string()))
}

fn info_of(i: &wgpu::AdapterInfo) -> GpuInfo {
    GpuInfo {
        name: i.name.clone(),
        backend: match i.backend {
            wgpu::Backend::Vulkan => "Vulkan",
            wgpu::Backend::Dx12 => "DX12",
            wgpu::Backend::Metal => "Metal",
            wgpu::Backend::Gl => "GL",
            wgpu::Backend::BrowserWebGpu => "WebGPU",
            wgpu::Backend::Noop => "none",
        },
        device_type: match i.device_type {
            wgpu::DeviceType::DiscreteGpu => DeviceType::Discrete,
            wgpu::DeviceType::IntegratedGpu => DeviceType::Integrated,
            wgpu::DeviceType::Cpu => DeviceType::Cpu,
            wgpu::DeviceType::VirtualGpu => DeviceType::Virtual,
            wgpu::DeviceType::Other => DeviceType::Other,
        },
        driver: if i.driver_info.is_empty() {
            i.driver.clone()
        } else {
            i.driver_info.clone()
        },
    }
}

/// Runs a future to completion on this thread, sleeping while it waits.
///
/// wgpu's setup calls are `async` (they must be on the web). On desktop
/// they finish immediately, so a full async runtime would be dead weight:
/// this is the whole of one, in safe code.
pub(crate) fn block_on<F: Future>(future: F) -> F::Output {
    /// Wakes the waiting thread.
    struct Unpark(std::thread::Thread);
    impl Wake for Unpark {
        fn wake(self: Arc<Self>) {
            self.0.unpark();
        }
    }
    let waker = Arc::new(Unpark(std::thread::current())).into();
    let mut cx = Context::from_waker(&waker);
    let mut future = pin!(future);
    loop {
        match future.as_mut().poll(&mut cx) {
            Poll::Ready(v) => return v,
            Poll::Pending => std::thread::park(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// R8: a named adapter that isn't there is an error, not llvmpipe.
    #[test]
    fn only_an_unnamed_gpu_falls_back_to_software() {
        assert!(software_fallback_allowed(None));
        assert!(!software_fallback_allowed(Some("RTX 9999".as_ref())));
    }

    /// A GPU of the test's own (these tests break it on purpose), or `None`
    /// on a machine with none.
    fn own_gpu() -> Option<Gpu> {
        match Gpu::headless() {
            Ok(g) => Some(g),
            Err(e) if std::env::var_os("KILN_REQUIRE_GPU").is_none() => {
                eprintln!("skipping: {e}");
                None
            }
            Err(e) => panic!("KILN_REQUIRE_GPU is set, but {e}"),
        }
    }

    #[test]
    fn simulate_loss_sets_the_flag_at_once() {
        let _one = crate::gpu_test("simulate_loss_sets_the_flag_at_once");
        let Some(gpu) = own_gpu() else { return };
        assert!(!gpu.is_lost());
        // With work still in flight, as after a frame's submit.
        let target = crate::Offscreen::new(&gpu, 64, 64);
        let mut frame = crate::FrameEncoder::new(&gpu, None);
        drop(frame.pass(target.target(), Some(kiln_math::LinearRgba::WHITE), "t"));
        frame.submit();
        gpu.simulate_loss();
        assert!(gpu.is_lost());
        // Waiting on a lost device returns instead of hanging.
        gpu.wait_idle();
    }

    /// A validation error (a kiln bug) panics in debug builds and tests
    /// (D46), naming the error.
    #[test]
    fn a_wgpu_error_panics_in_debug_builds() {
        let _one = crate::gpu_test("a_wgpu_error_panics_in_debug_builds");
        let Some(gpu) = own_gpu() else { return };
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _scope = kiln_alloc::enter(Scope::Renderer);
            // Mapped at creation, a size must be a multiple of 4.
            gpu.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("invalid on purpose"),
                size: 3,
                usage: wgpu::BufferUsages::MAP_WRITE,
                mapped_at_creation: true,
            })
        }));
        if cfg!(debug_assertions) {
            let err = result.expect_err("should have panicked");
            let msg = err
                .downcast_ref::<String>()
                .map(String::as_str)
                .unwrap_or_default();
            assert!(msg.starts_with("wgpu error (a bug in kiln)"), "{msg}");
        }
    }

    #[test]
    fn block_on_runs_ready_futures() {
        assert_eq!(block_on(async { 7 }), 7);
    }

    /// A future that is woken from another thread.
    #[test]
    fn block_on_waits_for_a_wake() {
        use std::sync::Mutex;
        struct Later(Arc<Mutex<(bool, Option<std::task::Waker>)>>);
        impl Future for Later {
            type Output = u32;
            fn poll(self: std::pin::Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<u32> {
                let mut s = self.0.lock().unwrap();
                if s.0 {
                    Poll::Ready(42)
                } else {
                    s.1 = Some(cx.waker().clone());
                    Poll::Pending
                }
            }
        }
        let state = Arc::new(Mutex::new((false, None::<std::task::Waker>)));
        let s2 = state.clone();
        let t = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(20));
            let mut s = s2.lock().unwrap();
            s.0 = true;
            if let Some(w) = s.1.take() {
                w.wake();
            }
        });
        assert_eq!(block_on(Later(state)), 42);
        t.join().unwrap();
    }
}
