//! One bounded settling period per launch or opt-in. Only the frame loop
//! knows which presented intervals represent uninterrupted gameplay.

use super::{FrameLoop, Instant, StartupPhase};
use crate::engine::logging;
use crate::engine::quality::{Preset, QualityLevel, ReflectionQuality, RenderScale};
use crate::engine::render::{GpuTiming, GpuTimingUnavailable};

const TARGET_MS: f64 = 1000.0 / 60.0;
const WINDOW: u16 = 90;
const WARMUP: u16 = 120;

pub(super) enum State {
    Off,
    Watching(Trial),
    Settled,
}

impl State {
    pub(super) const fn sampling(&self) -> bool {
        matches!(self, Self::Watching(_))
    }

    pub(super) fn interrupt(&mut self) {
        if let Self::Watching(trial) = self {
            trial.reset(trial.warmup.max(WARMUP));
        }
    }
}

struct Presented {
    begin: Instant,
    frame: u64,
    cpu_ms: f64,
    acquire_ms: f64,
    present_ms: f64,
}

#[derive(Default)]
struct Window {
    count: u16,
    cadence: f64,
    cpu: f64,
    acquire: f64,
    present: f64,
    first_frame: u64,
    last_sample: u64,
    samples: u16,
    gpu: f64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Signal {
    Pressure,
    Headroom,
    Hold,
}

impl Window {
    fn record(&mut self, previous: &Presented, begin: Instant, timing: GpuTiming) {
        // Bound an isolated OS stall's influence, never substitute simulation time.
        let bound = TARGET_MS * 2.0_f64;
        let elapsed = begin
            .saturating_duration_since(previous.begin)
            .as_secs_f64()
            * 1_000.0_f64;
        if self.count == 0 {
            self.first_frame = previous.frame;
        }
        self.count = self.count.saturating_add(1);
        self.cadence += elapsed.min(bound);
        self.cpu += previous.cpu_ms.min(bound);
        self.acquire += previous.acquire_ms.min(bound);
        self.present += previous.present_ms.min(bound);
        if let GpuTiming::Measured(sample) = timing
            && sample.id > self.last_sample
            && (self.first_frame..=previous.frame).contains(&sample.frame)
            && sample.milliseconds.is_finite()
            && sample.milliseconds > 0.0_f32
        {
            self.last_sample = sample.id;
            self.samples = self.samples.saturating_add(1);
            self.gpu += f64::from(sample.milliseconds).min(bound);
        }
    }

    fn signal(&self, paced: bool) -> Signal {
        let frames = f64::from(self.count);
        let cadence = self.cadence / frames;
        let gpu = self.gpu / f64::from(self.samples.max(1));
        let cpu = self.cpu / frames;
        let present = self.present / frames;
        // A timestamp span can include scheduling stalls. A long wait alone,
        // a busy CPU, a thin sample or a refresh-paced 60 Hz interval is ambiguous.
        let threshold = if paced { 1.10_f64 } else { 0.93_f64 } * TARGET_MS;
        let signal = if self.samples < WINDOW / 4
            || cpu > TARGET_MS * 0.75_f64
            || present > TARGET_MS * 0.5_f64
        {
            Signal::Hold
        } else if cadence > threshold && gpu > threshold * 0.95_f64 && gpu >= cadence * 0.8_f64 {
            Signal::Pressure
        } else if !paced && cadence < TARGET_MS * 0.65_f64 && gpu < TARGET_MS * 0.7_f64 {
            Signal::Headroom
        } else {
            Signal::Hold
        };
        logging::info(format_args!(
            "[auto-quality] frame={} cadence_ms={cadence:.2} cpu_bound_ms={cpu:.2} acquire_ms={:.2} present_ms={present:.2} gpu_ms={gpu:.2} samples={} paced={paced} {signal:?}",
            self.first_frame,
            self.acquire / frames,
            self.samples
        ));
        signal
    }
}

pub(super) struct Trial {
    ceiling: QualityLevel,
    previous: Option<Presented>,
    warmup: u16,
    window: Window,
    windows: u8,
    pressure: u8,
    headroom: u8,
    // One exploratory increase at most. Never oscillate after reducing cost.
    can_raise: bool,
}

enum Decision {
    Continue,
    Change(Preset),
    Settle,
}

impl Trial {
    fn new(ceiling: QualityLevel) -> Self {
        Self {
            ceiling,
            previous: None,
            warmup: WARMUP,
            window: Window::default(),
            windows: 0,
            pressure: 0,
            headroom: 0,
            can_raise: true,
        }
    }

    fn reset(&mut self, warmup: u16) {
        self.previous = None;
        self.warmup = warmup;
        self.window = Window::default();
        self.windows = 0;
        self.pressure = 0;
        self.headroom = 0;
    }

    fn observe(
        &mut self,
        current: Presented,
        timing: GpuTiming,
        paced: bool,
        preset: Preset,
    ) -> Decision {
        if self.warmup > 0 {
            self.warmup = self.warmup.saturating_sub(1);
            return Decision::Continue;
        }
        let begin = current.begin;
        let Some(previous) = self.previous.replace(current) else {
            return Decision::Continue;
        };
        self.window.record(&previous, begin, timing);
        if self.window.count < WINDOW {
            return Decision::Continue;
        }
        let signal = self.window.signal(paced);
        self.window = Window::default();
        self.windows = self.windows.saturating_add(1);
        self.pressure = if signal == Signal::Pressure {
            self.pressure.saturating_add(1)
        } else {
            0
        };
        self.headroom = if signal == Signal::Headroom {
            self.headroom.saturating_add(1)
        } else {
            0
        };
        let change = if self.pressure >= 2 {
            reduce(preset)
        } else if self.can_raise && self.headroom >= 4 {
            increase(preset, self.ceiling)
        } else {
            None
        };
        if let Some(next) = change {
            self.can_raise = false;
            self.reset(180);
            Decision::Change(next)
        } else if self.windows >= 12 || self.pressure >= 2 {
            Decision::Settle
        } else {
            Decision::Continue
        }
    }
}

/// Reduce lighting and reflections together before sacrificing pixels.
/// A disabled reflection source stays disabled and images never churn.
fn reduce(mut p: Preset) -> Option<Preset> {
    let previous = p;
    p.lighting = match p.lighting {
        QualityLevel::Ultra => QualityLevel::High,
        QualityLevel::High => QualityLevel::Medium,
        QualityLevel::Medium | QualityLevel::Low => QualityLevel::Low,
    };
    p.reflections = p.reflections.min(p.lighting.preset().reflections);
    if p == previous {
        p.scale = match p.scale {
            RenderScale::Native => RenderScale::Percent85,
            RenderScale::Percent85 => RenderScale::Percent75,
            RenderScale::Percent75 => return None,
        };
    }
    Some(p)
}

fn increase(mut p: Preset, ceiling: QualityLevel) -> Option<Preset> {
    let max = ceiling.preset();
    if p.scale < max.scale {
        p.scale = match p.scale {
            RenderScale::Percent75 => RenderScale::Percent85,
            RenderScale::Percent85 | RenderScale::Native => RenderScale::Native,
        };
    } else {
        if p.lighting >= ceiling {
            return None;
        }
        p.lighting = match p.lighting {
            QualityLevel::Low => QualityLevel::Medium,
            QualityLevel::Medium => QualityLevel::High,
            QualityLevel::High => QualityLevel::Ultra,
            QualityLevel::Ultra => return None,
        };
        if p.reflections != ReflectionQuality::Off {
            p.reflections = p.reflections.max(p.lighting.preset().reflections);
        }
    }
    Some(p)
}

impl FrameLoop<'_> {
    pub(super) fn sync_auto_quality(&mut self, launch: bool) {
        if !self.settings.auto_quality || self.settings.auto_suspended() {
            if !matches!(self.auto_quality, State::Off) {
                logging::info(format_args!(
                    "[auto-quality] manual ready={} requested={:?}",
                    self.ready_frames,
                    self.requested_graphics()
                ));
                self.auto_quality = State::Off;
            }
            return;
        }
        if matches!(self.auto_quality, State::Settled) || self.settings.auto_candidate.is_some() {
            return;
        }
        let (ceiling, texture_limit) = self
            .renderer
            .auto_quality_limits(self.settings.anti_aliasing);
        let saved = self.settings.selected_preset();
        let max = ceiling.preset();
        let validated = launch
            && saved.scale <= max.scale
            && saved.lighting <= max.lighting
            && saved.reflections <= max.reflections;
        let (base, mut selection) = if validated {
            (self.settings.quality_level(), saved)
        } else {
            // A fresh trial must demonstrate sustained GPU headroom before
            // requesting the denser grid and wave-normal diffuse lighting.
            let initial = ceiling.min(QualityLevel::High);
            (initial, initial.preset())
        };
        if saved.reflections == ReflectionQuality::Off {
            selection.reflections = ReflectionQuality::Off;
        }
        selection.textures = saved.textures.min(texture_limit);
        logging::info(format_args!(
            "[auto-quality] start base={base:?} revalidated={validated} {selection:?}"
        ));
        self.auto_quality = State::Watching(Trial::new(ceiling));
        self.settings.auto_candidate = Some((base, selection));
        if launch {
            self.request_renderer_graphics();
        } else {
            self.settings.request_graphics_reapply();
        }
    }

    pub(super) fn auto_gameplay(&self) -> bool {
        self.settings.auto_quality
            && self.startup == StartupPhase::Ready
            && self.current_level.is_some()
            && self.gameplay_active()
            && !self.prop_hunt_concealed()
            && self.menu_background.is_none()
            && self.display_confirmation.is_none()
            && !self.window_apply_in_flight
            && !self.renderer.transition_frozen()
            && self.renderer.graphics_transition_status().is_idle()
            && self.requested_graphics() == self.renderer.graphics_applied()
    }

    pub(super) fn observe_auto_frame(
        &mut self,
        begin: Instant,
        ui_done: Instant,
        swap_done: Instant,
        presented: bool,
    ) {
        let Some((base, preset)) = self.settings.auto_candidate else {
            return;
        };
        if self.current_level.is_some() && self.failed_graphics == Some(self.requested_graphics()) {
            logging::info("[auto-quality] request refused, ending trial");
            self.settings.auto_candidate = None;
            self.auto_quality = State::Settled;
            return;
        }
        if !presented || !self.auto_gameplay() {
            self.auto_quality.interrupt();
            return;
        }
        let timing = self.renderer.gpu_timing();
        let unsupported = matches!(
            timing,
            GpuTiming::Unavailable(
                GpuTimingUnavailable::AdapterUnsupported
                    | GpuTimingUnavailable::FeatureNotEnabled
                    | GpuTimingUnavailable::InvalidTimestampPeriod
                    | GpuTimingUnavailable::BenchmarkDisabled
            )
        );
        let State::Watching(trial) = &mut self.auto_quality else {
            return;
        };
        let decision = if unsupported || self.bench.pace_interval().is_some() {
            logging::info(format_args!(
                "[auto-quality] hold timing={} or explicit limiter",
                timing.status()
            ));
            Decision::Settle
        } else if let Some(acquire) = self.renderer.acquire_wait() {
            let current = Presented {
                begin,
                frame: self.renderer.frame_id(),
                cpu_ms: ui_done
                    .saturating_duration_since(begin)
                    .saturating_sub(acquire)
                    .as_secs_f64()
                    * 1_000.0_f64,
                acquire_ms: acquire.as_secs_f64() * 1_000.0_f64,
                present_ms: swap_done.saturating_duration_since(ui_done).as_secs_f64()
                    * 1_000.0_f64,
            };
            trial.observe(current, timing, self.renderer.display_paced(), preset)
        } else {
            trial.reset(trial.warmup.max(WARMUP));
            Decision::Continue
        };
        match decision {
            Decision::Continue => {}
            Decision::Change(next) => {
                logging::info(format_args!(
                    "[auto-quality] adjust ready={} {next:?}",
                    self.ready_frames
                ));
                self.settings.auto_candidate = Some((base, next));
                self.settings.request_graphics_reapply();
            }
            Decision::Settle => {
                logging::info(format_args!(
                    "[auto-quality] settled ready={} applied={:?}",
                    self.ready_frames,
                    self.renderer.graphics_applied()
                ));
                self.auto_quality = State::Settled;
                self.settings.auto_candidate = None;
                self.settings
                    .store_selection(base, preset, self.presentation_locks());
                self.save_settings();
            }
        }
    }
}
