//! Native adapter selection, device loss, surface configuration and acquisition.

use super::super::gpu_timing;
use super::super::surface::{
    self, DEPTH_FORMAT, SurfaceRecovery, SurfaceStatus, present_mode_label,
};
use super::{WgpuRenderer, startup};
use crate::engine::logging;
use crate::engine::render::cpu::view::DrawableSize;
use sdl3::video::Window;
use std::sync::{Arc, OnceLock};

/// The size-dependent depth attachment for the current drawable.
///
/// The texture is kept alongside its view: the view borrows GPU state, and
/// keeping the pair together makes the "recreated with the surface" ownership
/// obvious.
pub(super) struct DepthTarget {
    _texture: wgpu::Texture,
    pub(super) view: wgpu::TextureView,
}

/// Query the selected device without guessing from its model, process RSS
/// or installed system memory.
#[cfg(target_os = "macos")]
fn working_set_recommendation(adapter: &wgpu::Adapter) -> Option<u64> {
    use objc2_metal::MTLDevice;
    // SAFETY: Read one immutable property through the borrowed adapter
    // guard. No handle escapes and no HAL resource is mutated or destroyed.
    let metal = unsafe { adapter.as_hal::<wgpu::hal::api::Metal>() }?;
    Some(metal.raw_device().recommendedMaxWorkingSetSize())
}

/// Other native backends have no portable working-set hint.
#[cfg(not(target_os = "macos"))]
const fn working_set_recommendation(_: &wgpu::Adapter) -> Option<u64> {
    None
}

/// Five bind groups cover the complete world. A sixth enables instancing.
/// Check the actual negotiated texture, buffer, sampler and dispatch limits
/// before requesting a device, including the lower group-count path.
fn world_device_limits(available: &wgpu::Limits, budget: u64) -> Result<wgpu::Limits, String> {
    logging::info(format_args!("[wgpu] adapter limits {available:?}"));
    let requested = if std::env::var("PLACES_BENCH").as_deref() == Ok("1")
        && std::env::var("PLACES_BENCH_MAX_BIND_GROUPS").as_deref() == Ok("5")
    {
        5
    } else {
        6
    };
    // A fixed world can exceed WebGPU's default 128 MiB binding. The
    // geometry and its upload share the configured overlap budget.
    let storage = available
        .max_storage_buffer_binding_size
        .min(available.max_buffer_size)
        .min((budget / 2).max(wgpu::Limits::default().max_storage_buffer_binding_size));
    let required = wgpu::Limits {
        max_bind_groups: available.max_bind_groups.clamp(5, requested),
        // Larger shadow pools are optional. Use the adapter's actual layer
        // limit when admitting lighting instead of the portable minimum.
        max_texture_array_layers: available.max_texture_array_layers,
        max_texture_dimension_2d: available.max_texture_dimension_2d,
        max_buffer_size: storage.max(wgpu::Limits::default().max_buffer_size),
        max_storage_buffer_binding_size: storage,
        max_storage_buffers_per_shader_stage: 10,
        max_storage_buffers_in_fragment_stage: 10,
        max_sampled_textures_per_shader_stage: 18,
        ..wgpu::Limits::default()
    };
    let mut error = None;
    required.check_limits_with_fail_fn(available, true, |name, need, supported| {
        error = Some(format!(
            "World rendering requires {name}={need}, adapter supports {supported}"
        ));
    });
    error.map_or(Ok(required), Err)
}

/// Physical pixels must fit every size-dependent GPU attachment. Empty windows
/// remain a normal minimized state; failure stops before any allocation.
pub(super) fn validate_drawable(size: DrawableSize, maximum: u32) -> Result<(), String> {
    if size.is_empty() || (size.width <= maximum && size.height <= maximum) {
        return Ok(());
    }
    Err(format!(
        "The window drawable is {}x{} pixels; this GPU device supports at most {maximum} pixels per edge. Choose a smaller window resolution and restart Places.",
        size.width, size.height
    ))
}

/// What one acquisition attempt produced.
pub(super) enum Acquired {
    /// A surface texture is ready for the frame's render pass.
    Frame(wgpu::SurfaceTexture),
    /// No texture this frame; the surface is healthy and the frame is skipped.
    Skip,
}

pub(super) fn checked_allocations<T>(
    device: &wgpu::Device,
    device_lost: &OnceLock<String>,
    capture: impl FnOnce() -> Result<T, String>,
) -> Result<T, String> {
    let memory = device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
    let driver = device.push_error_scope(wgpu::ErrorFilter::Internal);
    let validation = device.push_error_scope(wgpu::ErrorFilter::Validation);
    let result = capture();
    let validation_error = pollster::block_on(validation.pop());
    let driver_error = pollster::block_on(driver.pop());
    let memory_error = pollster::block_on(memory.pop());
    check_native_device(device, device_lost)?;
    if let Some(error) = validation_error.or(driver_error).or(memory_error) {
        return Err(format!("GPU resource operation failed: {error}"));
    }
    result
}

fn check_native_device(
    device: &wgpu::Device,
    device_lost: &OnceLock<String>,
) -> Result<(), String> {
    if let Some(reason) = device_lost.get() {
        return Err(format!("wgpu device lost ({reason})"));
    }
    device
        .as_core()
        .ok_or("This operation requires a native wgpu device")?
        .check_is_valid()
        .map_err(|error| error.to_string())
}

/// Smaller host/device blocks reduce retained idle capacity without reducing
/// texture, lighting, geometry or animation data. Only developer cohorts may
/// select the former performance-oriented policy as a comparison control.
#[cfg(feature = "visual-diagnostics")]
fn device_memory_hints() -> wgpu::MemoryHints {
    if std::env::var("PLACES_BENCH").as_deref() == Ok("1")
        && std::env::var("PLACES_BENCH_MEMORY_POLICY").as_deref() == Ok("performance")
    {
        return wgpu::MemoryHints::Performance;
    }
    wgpu::MemoryHints::MemoryUsage
}

#[cfg(not(feature = "visual-diagnostics"))]
const fn device_memory_hints() -> wgpu::MemoryHints {
    wgpu::MemoryHints::MemoryUsage
}

impl WgpuRenderer {
    /// Creates the wgpu backend for an existing SDL window.
    ///
    /// The window is a plain SDL3 window: the raw-window-handle implementation
    /// reports its content view and wgpu attaches its own Metal layer, so no
    /// backend-specific window flags are requested.
    ///
    /// # Errors
    ///
    /// Returns an actionable message when this build has no backend for the
    /// target, when the surface cannot be created for the window, when no
    /// compatible native adapter exists, when the device request fails, or when
    /// the adapter is not the intended native backend.
    // one cohesive device/surface bootstrap
    pub fn new(window: &Window) -> Result<Self, String> {
        Self::new_pumped(window, &mut || Ok(()))
    }

    /// Cooperative owner-thread bootstrap. A native driver call can still
    /// block inside a poll; no preemption or wall-time deadline is promised.
    pub fn new_pumped(
        window: &Window,
        pump: &mut impl FnMut() -> Result<(), String>,
    ) -> Result<Self, String> {
        pump()?;
        let mut bootstrap = crate::engine::perf::loading::StageTimer::new("renderer-bootstrap");
        let backend = surface::NATIVE_BACKEND;
        let instance = surface::create_instance()?;

        bootstrap.step("instance");
        pump()?;
        let retained_window = window.clone();
        // SAFETY: the clone owns the same SDL handles. It is retained by the
        // renderer after its surface field, including during surface recovery.
        let wgpu_surface =
            unsafe { surface::create(&instance, &retained_window) }.map_err(|error| {
                format!(
                    "{} renderer: {error}.{}",
                    surface::native_backend_label(),
                    surface::DRIVER_HELP
                )
            })?;
        bootstrap.step("surface");
        let adapter = startup::owner_wait(
            surface::request_adapter(&instance, backend, Some(&wgpu_surface)),
            pump,
        )??;
        bootstrap.step("adapter-driver");
        let adapter_info = adapter.get_info();
        Self::check_native_backend(&adapter_info, backend)?;

        let capabilities = wgpu_surface.get_capabilities(&adapter);
        let format = surface::select_surface_format(&capabilities).ok_or_else(|| {
            format!(
                "the {} surface is not compatible with adapter '{}'",
                surface::native_backend_label(),
                adapter_info.name
            )
        })?;
        let present_mode = surface::select_present_mode(&capabilities, true);
        bootstrap.step("capabilities");
        let alpha_mode = surface::select_alpha_mode(&capabilities);

        let gpu_budget =
            crate::engine::resources::GpuBudget::new(working_set_recommendation(&adapter))?;
        logging::info(format_args!(
            "[wgpu] map GPU limit={} bytes, recommended working set={:?}",
            gpu_budget.limit, gpu_budget.working_set
        ));
        let required_limits = world_device_limits(&adapter.limits(), gpu_budget.limit)?;
        let (device, queue) = startup::owner_wait(
            async {
                adapter
                    .request_device(&wgpu::DeviceDescriptor {
                        label: Some("places-wgpu"),
                        required_limits,
                        required_features: gpu_timing::required_features(adapter.features()),
                        memory_hints: device_memory_hints(),
                        ..Default::default()
                    })
                    .await
            },
            pump,
        )?
        .map_err(|error| {
            format!(
                "wgpu could not create a device on '{}' ({}): {error}.{}",
                adapter_info.name,
                surface::native_backend_label(),
                surface::DRIVER_HELP
            )
        })?;
        bootstrap.step("device-driver");
        pump()?;
        logging::info(format!(
            "[wgpu] memory allocator policy: {:?}",
            device_memory_hints()
        ));
        #[cfg(feature = "visual-diagnostics")]
        Self::run_native_shader_probes(&device, &queue)?;
        let device_lost = Self::watch_device_loss(&device);
        let (width, height) = window.size_in_pixels();
        validate_drawable(
            DrawableSize::new(width, height),
            device.limits().max_texture_dimension_2d,
        )?;
        let mut renderer = Self::assemble(
            instance,
            Some(wgpu_surface),
            Some(capabilities),
            adapter,
            adapter_info,
            gpu_budget,
            device,
            queue,
            format,
            present_mode,
            alpha_mode,
            DrawableSize::new(width, height),
            device_lost,
        );
        bootstrap.step("project-resources");
        pump()?;
        renderer.window = Some(retained_window);
        Ok(renderer)
    }

    /// Refuses an adapter from any backend but the one that was selected.
    fn check_native_backend(
        info: &wgpu::AdapterInfo,
        expected: wgpu::Backend,
    ) -> Result<(), String> {
        if info.backend == expected {
            return Ok(());
        }
        Err(format!(
            "wgpu selected the {:?} backend ('{}') but {expected:?} was selected; \
             the wgpu path does not fall back to another backend",
            info.backend, info.name
        ))
    }

    /// Installs the device-lost callback.
    ///
    /// The callback only records the reason; the main thread reports it once
    /// and stops issuing GPU work.
    fn watch_device_loss(device: &wgpu::Device) -> Arc<OnceLock<String>> {
        let slot = Arc::new(OnceLock::new());
        let writer = Arc::clone(&slot);
        device.set_device_lost_callback(move |reason, message| {
            let _first_reason = writer.get_or_init(|| format!("{reason:?}: {message}"));
        });
        slot
    }

    /// Selects the mode now and applies it with the next drawable size before acquisition.
    ///
    /// Returns the interval the presentation mode corresponds to (`1` for the
    /// synchronized FIFO path, `0` for immediate).
    pub fn set_swap_interval(&mut self, want_vsync: bool) -> i32 {
        if self.check_device_lost() {
            return i32::from(self.config.present_mode != wgpu::PresentMode::Immediate);
        }
        self.vsync = want_vsync;
        let Some(capabilities) = self.capabilities.as_ref() else {
            // A headless (compiler) renderer has no presentation mode.
            return 1;
        };
        let mode = surface::select_present_mode(capabilities, want_vsync);
        if mode != self.config.present_mode {
            self.pending_frame = None;
            self.config.present_mode = mode;
            self.needs_configure = true;
        }
        logging::info(format!(
            "[wgpu] present mode {} (VSync requested: {want_vsync})",
            present_mode_label(mode),
        ));
        // Report the interval the selected mode really corresponds to: a
        // surface that cannot present immediately keeps the synchronized path.
        i32::from(mode != wgpu::PresentMode::Immediate)
    }

    /// Actual selected mode; requested vertical synchronization alone is insufficient evidence.
    pub const fn presentation_mode(&self) -> &'static str {
        present_mode_label(self.config.present_mode)
    }

    /// Actual physical dimensions used by the scene projection.
    #[must_use]
    pub const fn drawable_size(&self) -> DrawableSize {
        self.drawable_size
    }

    /// Record a new physical size. Zero-sized windows wait for restoration.
    pub fn set_drawable_size(&mut self, size: DrawableSize) -> bool {
        if self.drawable_size == size {
            return false;
        }
        self.release_receiver_history();
        self.drawable_size = size;
        self.needs_configure = true;
        self.invalidate_frame();
        if let Err(error) = validate_drawable(size, self.device.limits().max_texture_dimension_2d) {
            self.mark_fatal(error);
        }
        #[cfg(feature = "visual-diagnostics")]
        self.trace_gpu_resources("drawable-changed");
        true
    }

    /// A frame and its HUD can only be replayed against the resources and size
    /// they were rendered with. Retiring them also releases a held swapchain
    /// image before a resize, install or fatal-device shutdown.
    pub(super) fn invalidate_frame(&mut self) {
        self.pending_frame = None;
        self.last_frame = None;
        self.last_ui.clear();
    }

    pub(super) fn acquire_scene(&mut self, timed: bool) -> Option<wgpu::SurfaceTexture> {
        let begin = timed.then(std::time::Instant::now);
        let _work = crate::engine::perf::workload::span("acquire", 1);
        let acquired = self.acquire_frame();
        self.acquire_wait = begin.map(|start| start.elapsed());
        match acquired {
            Acquired::Frame(texture) => Some(texture),
            Acquired::Skip => None,
        }
    }

    /// Waits for submitted GPU work to finish (`PLACES_BENCH_FINISH`).
    pub fn finish(&self) {
        if let Err(error) = self.device.poll(wgpu::PollType::wait_indefinitely()) {
            logging::warn_once(
                "wgpu-finish",
                format!("[wgpu] could not finish GPU work: {error}"),
            );
        }
    }

    /// The fatal error that stopped the renderer, if any.
    #[must_use]
    pub fn fatal_error(&self) -> Option<&str> {
        self.fatal.as_deref()
    }

    /// Brings the surface configuration and the depth target up to date.
    ///
    /// This is the one place size-dependent wgpu resources are rebuilt: the
    /// surface configuration follows the configured size, and the depth target
    /// is recreated only when its size actually changed. Both are skipped while
    /// the drawable is zero-sized or the renderer is fatal.
    pub(super) fn ensure_ready(&mut self) {
        if self.drawable_size.is_empty() || self.fatal.is_some() {
            return;
        }
        if let Err(error) = validate_drawable(
            self.drawable_size,
            self.device.limits().max_texture_dimension_2d,
        ) {
            self.pending_frame = None;
            self.mark_fatal(error);
            return;
        }
        if self.post.is_none() && self.depth_size != self.drawable_size {
            self.depth = Some(Self::create_depth(&self.device, self.drawable_size));
            self.depth_size = self.drawable_size;
        }
        if self.needs_configure {
            // `Surface::configure` must not run while a texture from the
            // surface is alive, and the window may not be zero-sized.
            self.pending_frame = None;
            self.config.width = self.drawable_size.width;
            self.config.height = self.drawable_size.height;
            if let Some(surface) = self.surface.as_ref() {
                let latency = surface::desired_frame_latency(
                    self.adapter_info.backend,
                    self.config.present_mode,
                );
                self.config.desired_maximum_frame_latency = latency;
                surface.configure(&self.device, &self.config);
                logging::info(format!(
                    "[wgpu] configured {}x{} | present mode {} | desired maximum frame latency {latency}",
                    self.config.width,
                    self.config.height,
                    present_mode_label(self.config.present_mode),
                ));
            }
            self.needs_configure = false;
        }
    }

    /// Creates the main depth attachment at `size`.
    pub(super) fn create_depth(device: &wgpu::Device, size: DrawableSize) -> DepthTarget {
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("places-wgpu-depth"),
            size: wgpu::Extent3d {
                width: size.width.max(1),
                height: size.height.max(1),
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            texture_binding_view_dimension: None,
            format: DEPTH_FORMAT,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        DepthTarget {
            _texture: texture,
            view,
        }
    }

    /// Acquires the next surface texture, applying the recovery policy.
    ///
    /// At most one recovery attempt is made per call: a status that survives
    /// its own recovery skips the frame rather than looping.
    pub(super) fn acquire_frame(&mut self) -> Acquired {
        self.acquire_frame_attempt(false)
    }

    /// A second attempt preserves loss/fatal handling without another retry.
    fn acquire_frame_attempt(&mut self, reconfigured: bool) -> Acquired {
        let Some(surface) = self.surface.as_ref() else {
            // Headless (compiler) renderer: no frame is ever acquired.
            return Acquired::Skip;
        };
        match surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(texture)
            | wgpu::CurrentSurfaceTexture::Suboptimal(texture) => Acquired::Frame(texture),
            wgpu::CurrentSurfaceTexture::Timeout => {
                self.recover(SurfaceStatus::Timeout, reconfigured)
            }
            wgpu::CurrentSurfaceTexture::Occluded => {
                if std::env::var("PLACES_BENCH").as_deref() == Ok("1") {
                    logging::warn_once(
                        "pilot-surface-occluded",
                        "[pilot-surface] raw acquire status is Occluded",
                    );
                }
                self.recover(SurfaceStatus::Occluded, reconfigured)
            }
            wgpu::CurrentSurfaceTexture::Outdated => {
                self.recover(SurfaceStatus::Outdated, reconfigured)
            }
            wgpu::CurrentSurfaceTexture::Lost => self.recover(SurfaceStatus::Lost, reconfigured),
            wgpu::CurrentSurfaceTexture::Validation => {
                self.recover(SurfaceStatus::Validation, reconfigured)
            }
        }
    }

    /// Applies the surface recovery policy for one non-success status.
    fn recover(&mut self, status: SurfaceStatus, reconfigured: bool) -> Acquired {
        let recovery = if reconfigured {
            status.recovery_after_reconfigure()
        } else {
            status.recovery()
        };
        match recovery {
            SurfaceRecovery::Reconfigure => self.retry_after_reconfigure(),
            SurfaceRecovery::Recreate => {
                logging::warn_once(
                    "wgpu-surface-lost",
                    "[wgpu] surface lost; recreating it on the next presentation",
                );
                self.surface_lost = true;
                Acquired::Skip
            }
            SurfaceRecovery::Fatal => {
                self.mark_fatal(
                    "wgpu reported a validation error while acquiring a surface texture"
                        .to_string(),
                );
                Acquired::Skip
            }
            SurfaceRecovery::Skip => {
                if status == SurfaceStatus::Timeout {
                    logging::warn_once(
                        "wgpu-surface-timeout",
                        "[wgpu] surface acquisition timed out; skipping frames until it recovers",
                    );
                } else if status == SurfaceStatus::Outdated {
                    logging::warn_once(
                        "wgpu-surface-outdated-retry",
                        "[wgpu] the surface did not recover after reconfiguring; skipping the frame",
                    );
                }
                Acquired::Skip
            }
        }
    }

    /// Reconfigures once and retries the acquisition once.
    fn retry_after_reconfigure(&mut self) -> Acquired {
        logging::warn_once(
            "wgpu-surface-outdated",
            "[wgpu] surface configuration outdated; reconfiguring once",
        );
        self.needs_configure = true;
        self.ensure_ready();
        if self.fatal.is_some() || self.needs_configure || self.drawable_size.is_empty() {
            Acquired::Skip
        } else {
            self.acquire_frame_attempt(true)
        }
    }

    /// Recreates the surface from the SDL window and reconfigures it.
    pub(super) fn recreate_surface(&mut self) {
        self.surface_lost = false;
        // The old surface must not be replaced while one of its textures is
        // alive; the frame is dropped first.
        self.pending_frame = None;
        let Some(window) = self.window.as_ref() else {
            self.mark_fatal(
                "Cannot recreate a surface without its retained SDL window".to_string(),
            );
            return;
        };
        // SAFETY: the renderer retains this exact window until after surface drop.
        match unsafe { surface::create(&self.instance, window) } {
            Ok(recreated) => {
                let capabilities = recreated.get_capabilities(&self.adapter);
                if let Err(error) =
                    surface::refresh_configuration(&mut self.config, &capabilities, self.vsync)
                {
                    self.mark_fatal(error);
                    return;
                }
                self.invalidate_frame();
                self.capabilities = Some(capabilities);
                self.surface = Some(recreated);
                self.needs_configure = true;
                self.ensure_ready();
                logging::info(format!(
                    "[wgpu] surface recreated for the SDL window ({}x{})",
                    self.drawable_size.width, self.drawable_size.height
                ));
                #[cfg(feature = "visual-diagnostics")]
                self.trace_gpu_resources("surface-recreated");
            }
            Err(error) => {
                self.mark_fatal(format!("wgpu could not recreate the lost surface: {error}"));
            }
        }
    }

    /// Drains callback work so device-loss and validation reports are seen.
    pub(super) fn poll_device(&mut self) {
        self.poll_submitted(None);
    }

    pub(super) fn poll_submitted(&mut self, previous: Option<wgpu::SubmissionIndex>) {
        let mode = previous.map_or(wgpu::PollType::Poll, |index| wgpu::PollType::Wait {
            submission_index: Some(index),
            timeout: Some(std::time::Duration::from_millis(100)),
        });
        // A slow first submission may still be compiling pipelines. Let
        // normal polling collect the callbacks if it exceeds the wait.
        let result = match self.device.poll(mode) {
            Err(wgpu::PollError::Timeout) => self.device.poll(wgpu::PollType::Poll),
            result => result,
        };
        if let Err(error) = result {
            logging::warn_once("wgpu-poll", format!("[wgpu] device poll failed: {error}"));
        }
        if !self.check_device_lost() {
            let _ready = self.reap_submitted();
            self.gpu_timer.collect_ready(&self.device, &self.queue);
        }
    }

    /// Reports and records a device loss, once.
    ///
    /// Returns `true` while the renderer is fatal, so every facade call becomes
    /// a no-op instead of issuing GPU work on a lost device.
    pub(super) fn check_device_lost(&mut self) -> bool {
        if self.fatal.is_some() {
            return true;
        }
        let reported = self.device_lost.get().cloned();
        if let Some(reported_size) = reported {
            self.mark_fatal(format!("wgpu device lost ({reported_size})"));
            return true;
        }
        false
    }

    /// Records the first fatal error and reports it exactly once.
    pub(super) fn mark_fatal(&mut self, message: String) {
        if self.fatal.is_none() {
            self.invalidate_frame();
            self.prepared_install = None;
            logging::warn(format!("[wgpu] fatal device error: {message}"));
            self.fatal = Some(message);
            #[cfg(feature = "visual-diagnostics")]
            self.trace_gpu_resources("fatal");
        }
    }
}
