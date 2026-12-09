//! A window's surface: the screen buffers kiln draws into and presents.

use crate::gpu::Gpu;
use crate::{RenderError, Target, TargetFormat};
use kiln_alloc::Scope;

/// How presented frames are paced.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PresentMode {
    /// Vsync: one frame per screen refresh. Waiting for a free screen
    /// buffer is what paces the whole engine (D25). The default.
    #[default]
    Vsync,
    /// As fast as possible, for benchmarks. Uses `Immediate` (may tear) if
    /// the GPU offers it, else `Mailbox`, else falls back to vsync.
    Uncapped,
}

/// How a [`Surface`] is set up.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SurfaceSettings {
    /// Vsync or uncapped.
    pub present_mode: PresentMode,
    /// How many frames the CPU may queue ahead of the screen. 2 (the
    /// default) keeps the GPU busy; 1 can halve the frame rate when a frame
    /// takes longer than a refresh, and measured no lower latency (D25).
    pub max_frame_latency: u32,
}

impl Default for SurfaceSettings {
    fn default() -> SurfaceSettings {
        SurfaceSettings {
            present_mode: PresentMode::Vsync,
            max_frame_latency: 2,
        }
    }
}

/// What [`Surface::acquire`] got.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Acquired {
    /// A screen buffer is held, ready to draw into and present.
    Ready,
    /// No buffer this time: the window is minimized, hidden or zero-sized,
    /// or the GPU timed out. Skip drawing and try again next frame.
    Skipped,
}

/// Recreates the OS surface for the window (it can be lost, e.g. when the
/// display changes).
type MakeSurface = Box<dyn Fn(&wgpu::Instance) -> Result<wgpu::Surface<'static>, RenderError>>;

/// A window's screen buffers ("swap chain").
///
/// Frame order (D25): [`present`](Surface::present) the finished frame, then
/// immediately [`acquire`](Surface::acquire) the next buffer. With vsync the
/// wait for a free buffer happens inside `acquire`, so it falls *between*
/// frames, and the input the next frame reads is fresh (under 0.4 ms old,
/// against 16.6 ms when acquiring at the start of a frame).
pub struct Surface {
    raw: wgpu::Surface<'static>,
    make: MakeSurface,
    config: wgpu::SurfaceConfiguration,
    /// The `*Srgb` format draws use (may differ from `config.format`).
    view_format: wgpu::TextureFormat,
    available_modes: Vec<wgpu::PresentMode>,
    settings: SurfaceSettings,
    /// The buffer acquired for the next frame, and its view.
    current: Option<(wgpu::SurfaceTexture, wgpu::TextureView)>,
    /// The held buffer came back "suboptimal": reconfigure after it is
    /// shown (R10).
    stale: bool,
    /// Presents so far, and the present after which a suboptimal surface
    /// was last reconfigured: at most once a second's worth (60 presents),
    /// so a platform that always says "suboptimal" isn't rebuilt every
    /// frame.
    presents: u64,
    last_fix: Option<u64>,
}

impl std::fmt::Debug for Surface {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Surface")
            .field("size", &(self.config.width, self.config.height))
            .field("format", &self.view_format)
            .field("present_mode", &self.config.present_mode)
            .field("holding_a_buffer", &self.current.is_some())
            .finish_non_exhaustive()
    }
}

impl Surface {
    pub(crate) fn new(
        gpu: &Gpu,
        raw: wgpu::Surface<'static>,
        make: MakeSurface,
        width: u32,
        height: u32,
        settings: SurfaceSettings,
    ) -> Result<Surface, RenderError> {
        let caps = raw.get_capabilities(&gpu.adapter);
        let (format, view_format) = pick_format(&caps.formats)
            .ok_or_else(|| RenderError::Surface("the window offers no colour format".into()))?;
        let config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format,
            color_space: wgpu::SurfaceColorSpace::Auto,
            view_formats: if view_format == format {
                vec![]
            } else {
                vec![view_format]
            },
            alpha_mode: wgpu::CompositeAlphaMode::Auto,
            width,
            height,
            desired_maximum_frame_latency: settings.max_frame_latency.max(1),
            present_mode: pick_present_mode(settings.present_mode, &caps.present_modes),
        };
        let mut surface = Surface {
            raw,
            make,
            config,
            view_format,
            available_modes: caps.present_modes,
            settings,
            current: None,
            stale: false,
            presents: 0,
            last_fix: None,
        };
        surface.configure(gpu);
        Ok(surface)
    }

    /// The format to build pipelines for (always an `*Srgb` one if the
    /// window offers it, so linear colours are encoded for the screen).
    #[must_use]
    pub fn format(&self) -> TargetFormat {
        TargetFormat::color_only(self.view_format)
    }

    /// Width and height in pixels.
    #[must_use]
    pub fn size(&self) -> (u32, u32) {
        (self.config.width, self.config.height)
    }

    /// The settings asked for.
    #[must_use]
    pub fn settings(&self) -> SurfaceSettings {
        self.settings
    }

    /// The pacing actually in use, e.g. "Fifo" or "Immediate".
    #[must_use]
    pub fn present_mode_name(&self) -> &'static str {
        match self.config.present_mode {
            wgpu::PresentMode::Fifo => "Fifo (vsync)",
            wgpu::PresentMode::FifoRelaxed => "FifoRelaxed",
            wgpu::PresentMode::Mailbox => "Mailbox",
            wgpu::PresentMode::Immediate => "Immediate",
            wgpu::PresentMode::AutoVsync => "AutoVsync",
            wgpu::PresentMode::AutoNoVsync => "AutoNoVsync",
        }
    }

    /// The format's name, e.g. "Bgra8UnormSrgb".
    #[must_use]
    pub fn format_name(&self) -> String {
        format!("{:?}", self.view_format)
    }

    /// Changes the size (when the window is resized). Drops the held buffer,
    /// so call [`acquire`](Surface::acquire) again before drawing. A zero
    /// size (minimized) pauses the surface until a real size arrives.
    pub fn resize(&mut self, gpu: &Gpu, width: u32, height: u32) {
        if (width, height) == (self.config.width, self.config.height) {
            return;
        }
        let _scope = kiln_alloc::enter(Scope::Renderer);
        self.current = None;
        self.stale = false;
        self.config.width = width;
        self.config.height = height;
        self.configure(gpu);
    }

    /// Switches between vsync and uncapped. Drops the held buffer.
    pub fn set_present_mode(&mut self, gpu: &Gpu, mode: PresentMode) {
        let _scope = kiln_alloc::enter(Scope::Renderer);
        self.settings.present_mode = mode;
        self.current = None;
        self.config.present_mode = pick_present_mode(mode, &self.available_modes);
        self.configure(gpu);
    }

    fn configure(&mut self, gpu: &Gpu) {
        if self.config.width > 0 && self.config.height > 0 {
            self.raw.configure(&gpu.device, &self.config);
        }
    }

    /// Gets the next screen buffer and holds it for the next frame. With
    /// vsync this is where the CPU waits for the screen. Does nothing if a
    /// buffer is already held.
    ///
    /// Handles what the OS throws at it: an outdated buffer (the window
    /// changed) reconfigures and tries again, and a lost surface is
    /// recreated. If that still gives no buffer, it returns
    /// [`Acquired::Skipped`] and the frame isn't drawn. A *suboptimal*
    /// buffer still works: it is drawn and shown, and the surface is
    /// reconfigured after (D90, R10: dropping it cost a swapchain rebuild
    /// and often a skipped frame per acquire during a live resize).
    pub fn acquire(&mut self, gpu: &Gpu) -> Acquired {
        if self.current.is_some() {
            return Acquired::Ready;
        }
        if self.config.width == 0 || self.config.height == 0 {
            return Acquired::Skipped;
        }
        let _scope = kiln_alloc::enter(Scope::Renderer);
        for _attempt in 0..2 {
            match self.raw.get_current_texture() {
                wgpu::CurrentSurfaceTexture::Success(texture) => {
                    let view = texture.texture.create_view(&wgpu::TextureViewDescriptor {
                        format: Some(self.view_format),
                        ..Default::default()
                    });
                    self.current = Some((texture, view));
                    return Acquired::Ready;
                }
                // Usable, but no longer the best fit: draw it, then
                // reconfigure once it is shown.
                wgpu::CurrentSurfaceTexture::Suboptimal(texture) => {
                    let view = texture.texture.create_view(&wgpu::TextureViewDescriptor {
                        format: Some(self.view_format),
                        ..Default::default()
                    });
                    self.current = Some((texture, view));
                    self.stale = true;
                    return Acquired::Ready;
                }
                wgpu::CurrentSurfaceTexture::Outdated | wgpu::CurrentSurfaceTexture::Validation => {
                    self.configure(gpu);
                }
                wgpu::CurrentSurfaceTexture::Lost => match (self.make)(&gpu.instance) {
                    Ok(raw) => {
                        self.raw = raw;
                        self.configure(gpu);
                    }
                    Err(_) => return Acquired::Skipped,
                },
                wgpu::CurrentSurfaceTexture::Timeout | wgpu::CurrentSurfaceTexture::Occluded => {
                    return Acquired::Skipped;
                }
            }
        }
        Acquired::Skipped
    }

    /// The held buffer, to draw into. `None` if [`acquire`](Surface::acquire)
    /// was skipped.
    #[must_use]
    pub fn target(&self) -> Option<Target<'_>> {
        self.current.as_ref().map(|(_, view)| Target {
            view,
            resolve: None,
            depth: None,
            format: TargetFormat::color_only(self.view_format),
            width: self.config.width,
            height: self.config.height,
        })
    }

    /// Shows the held buffer on screen. Returns false if none was held.
    pub fn present(&mut self, gpu: &Gpu) -> bool {
        let Some((texture, view)) = self.current.take() else {
            return false;
        };
        let _scope = kiln_alloc::enter(Scope::Renderer);
        drop(view);
        gpu.queue.present(texture);
        self.presents += 1;
        if std::mem::take(&mut self.stale) && should_fix(self.presents, self.last_fix) {
            self.configure(gpu);
            self.last_fix = Some(self.presents);
        }
        true
    }
}

/// Whether to reconfigure a suboptimal surface after present `n`: not if
/// that was done in the last 60 presents (R10).
fn should_fix(n: u64, last: Option<u64>) -> bool {
    last.is_none_or(|l| n - l >= 60)
}

/// The swap-chain format and the `*Srgb` format to draw with: the first
/// sRGB format offered (D25), or the first format with sRGB added as a view
/// format.
pub(crate) fn pick_format(
    formats: &[wgpu::TextureFormat],
) -> Option<(wgpu::TextureFormat, wgpu::TextureFormat)> {
    if let Some(&f) = formats.iter().find(|f| f.remove_srgb_suffix() != **f) {
        return Some((f, f));
    }
    let &f = formats.first()?;
    Some((f, f.add_srgb_suffix()))
}

/// The wgpu present mode for `mode`, given what the surface offers.
pub(crate) fn pick_present_mode(
    mode: PresentMode,
    available: &[wgpu::PresentMode],
) -> wgpu::PresentMode {
    match mode {
        // Every surface supports Fifo.
        PresentMode::Vsync => wgpu::PresentMode::Fifo,
        PresentMode::Uncapped => [wgpu::PresentMode::Immediate, wgpu::PresentMode::Mailbox]
            .into_iter()
            .find(|m| available.contains(m))
            .unwrap_or(wgpu::PresentMode::Fifo),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// R10: a suboptimal surface is reconfigured at most once in 60
    /// presents.
    #[test]
    fn suboptimal_fixes_are_spaced_out() {
        assert!(should_fix(1, None));
        assert!(!should_fix(30, Some(1)));
        assert!(should_fix(61, Some(1)));
    }
    use wgpu::PresentMode as W;
    use wgpu::TextureFormat as F;

    #[test]
    fn picks_the_first_srgb_format() {
        let f = [F::Bgra8Unorm, F::Rgba8UnormSrgb, F::Bgra8UnormSrgb];
        assert_eq!(
            pick_format(&f),
            Some((F::Rgba8UnormSrgb, F::Rgba8UnormSrgb))
        );
    }

    #[test]
    fn adds_srgb_as_a_view_format_when_none_is_offered() {
        let f = [F::Bgra8Unorm, F::Rgba16Float];
        assert_eq!(pick_format(&f), Some((F::Bgra8Unorm, F::Bgra8UnormSrgb)));
        assert_eq!(pick_format(&[]), None);
    }

    #[test]
    fn uncapped_prefers_immediate_then_mailbox() {
        let all = [W::Fifo, W::Mailbox, W::Immediate];
        assert_eq!(pick_present_mode(PresentMode::Vsync, &all), W::Fifo);
        assert_eq!(pick_present_mode(PresentMode::Uncapped, &all), W::Immediate);
        assert_eq!(
            pick_present_mode(PresentMode::Uncapped, &[W::Fifo, W::Mailbox]),
            W::Mailbox
        );
        assert_eq!(
            pick_present_mode(PresentMode::Uncapped, &[W::Fifo]),
            W::Fifo
        );
    }
}
