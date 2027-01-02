//! The editor's shared-engine viewport and its camera/input policy.

mod camera;
pub(super) mod dragging;
mod overlay;
mod picking;
pub(super) mod preview;
mod test_runtime;

use std::{borrow::Cow, collections::BTreeMap, sync::Arc, time::Instant};

use glam::Vec3;
use sdl3::event::Event;
use sdl3::keyboard::Keycode;
use sdl3::mouse::{MouseButton, MouseWheelDirection};
use sdl3::video::Window;

use camera::Camera;
pub(super) use picking::WallPicking;
use picking::{PickObject, PickScene};
use preview::{Preview, PreviewWorker};
pub(super) use test_runtime::TestReturn;

use super::document::ObjectId;
use crate::engine::level::LevelDef;
use crate::engine::quality::{QualityLevel, ReflectionQuality};
use crate::engine::render::{DrawableSize, Renderer, Vertex};
use crate::engine::spatial::Aabb;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Drag {
    Idle,
    Orbit,
    Pan,
}

enum PreviewMode {
    Inspect,
    Authored,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum EditorPreview {
    Document,
    Draft,
}

enum PipelineReadiness {
    Preparing,
    Ready,
    Failed(String),
}

#[derive(Clone, Copy)]
enum ViewportError<'a> {
    Backend(&'a str),
    Request(&'a str),
}

fn status_text<'a>(message: &'a str, viewport_error: Option<ViewportError<'_>>) -> Cow<'a, str> {
    match viewport_error {
        Some(ViewportError::Backend(error))
            if message.strip_prefix(super::playtest::TEST_STOPPED_PREFIX) == Some(error) =>
        {
            Cow::Borrowed(message)
        }
        Some(ViewportError::Backend(error) | ViewportError::Request(error)) => {
            Cow::Owned(format!("Viewport: {error}"))
        }
        None => Cow::Borrowed(message),
    }
}

fn admission_error(metrics: &serde_json::Value) -> Option<&str> {
    metrics
        .get("admission_error")
        .and_then(serde_json::Value::as_str)
}

fn clear_admission_error(metrics: &mut serde_json::Value) {
    if let Some(metrics_object) = metrics.as_object_mut() {
        drop(metrics_object.remove("admission_error"));
    }
}

type ResidentModels =
    std::collections::BTreeMap<String, std::sync::Weak<crate::engine::props::LoadedPropAsset>>;

#[derive(Clone, Copy, PartialEq, Eq)]
enum PreviewClock {
    Still,
    Environment,
    FloatingProps,
}

impl PreviewClock {
    const fn for_scene(level: &LevelDef, float_count: usize) -> Self {
        if float_count > 0 {
            Self::FloatingProps
        } else if !level.water.is_empty()
            || !level.effects.is_empty()
            || !level.animated_emissions.is_empty()
            || level.weather.is_some()
        {
            Self::Environment
        } else {
            Self::Still
        }
    }
}

struct PreviewCommit {
    models: ResidentModels,
    stamp: Option<preview::Stamp>,
    mesh: std::sync::Arc<crate::engine::render::LevelMesh>,
    floor: crate::engine::level::WalkableFloor,
    doors: Vec<crate::engine::collision::DoorCollider>,
    objects: Option<Vec<PickObject>>,
    clock: PreviewClock,
}

enum HighlightStyle {
    Diagnostic,
    Placement,
}

/// The direction of travel and sampled landing contacts of a pending climb.
#[derive(Clone, Copy)]
pub(super) struct AscentGuide {
    pub path: [Vec3; 4],
    pub attached: [bool; 2],
    pub obstruction: Option<Vec3>,
}

pub(super) struct Viewport {
    testing: test_runtime::Testing,
    layout: super::ui::layout::Layout,
    focus: super::focus::Focus,
    identity_map: Vec<(ObjectId, ObjectId)>,
    wall_handles: BTreeMap<ObjectId, [[f32; 3]; 2]>,
    segment_footprints: Vec<Option<[glam::Vec2; 4]>>,
    renderer: Renderer,
    pipelines: PipelineReadiness,
    worker: PreviewWorker,
    camera: Camera,
    room_camera: Option<Camera>,
    ascent: Option<AscentGuide>,
    guide_vertices: Vec<Vertex>,
    models: ResidentModels,
    objects: PickScene,
    clock: PreviewClock,
    play_mesh: Option<std::sync::Arc<crate::engine::render::LevelMesh>>,
    play_floor: crate::engine::level::WalkableFloor,
    play_doors: Arc<[crate::engine::collision::DoorCollider]>,
    pending_preview: Option<PreviewCommit>,
    published: Option<preview::Stamp>,
    upload_samples: Vec<f64>,
    volume_guides: Vec<overlay::VolumeGuide>,
    horde_guides: Vec<overlay::HordeGuide>,
    player_start: Option<(Vec3, f32)>,
    duct_guides: Vec<super::tools::ducts::Guide>,
    room_handles: Vec<[[f32; 3]; 4]>,
    navigation_coverage: Vec<super::safety::navigation::Coverage>,
    navigation_route: Vec<Vec3>,
    navigation_start: Option<Vec3>,
    navigation_goal: Option<Vec3>,
    selected: Option<ObjectId>,
    pub(super) selected_rooms: Option<std::collections::BTreeSet<usize>>,
    highlight_bounds: Option<Aabb>,
    highlight_surfaces: Vec<[[f32; 3]; 3]>,
    placement_marker: Option<Vec3>,
    highlight_style: HighlightStyle,
    size: DrawableSize,
    window_size: (u32, u32),
    drag: Drag,
    movement: Vec<Keycode>,
    preview_mode: PreviewMode,
    lighting: QualityLevel,
    changing_lighting: bool,
    uploading: bool,
    editor_preview: EditorPreview,
    frame_next: bool,
    last_frame: Instant,
    requested: Option<Instant>,
    preview_metrics: serde_json::Value,
}

impl Viewport {
    pub fn new(
        window: &Window,
        performance_test: bool,
        pump: &mut impl FnMut() -> Result<(), String>,
    ) -> Result<Self, String> {
        let mut renderer = Renderer::new_pumped(window, pump)?;
        renderer.set_editor_ui();
        renderer.set_quality(QualityLevel::High);
        renderer.set_lighting_quality(QualityLevel::DEFAULT);
        renderer.set_reflection_quality(ReflectionQuality::default_for(QualityLevel::DEFAULT));
        renderer.set_bloom_enabled(true);
        renderer.set_visual_style(0.0, 0.0);
        renderer.set_texture_filtering("high");
        let interval = renderer.set_swap_interval(!performance_test);
        if performance_test && interval != 0_i32 {
            return Err("Editor performance testing requires Immediate presentation, unsupported by this surface".into());
        }
        let (width, height) = window.size_in_pixels();
        Ok(Self {
            testing: test_runtime::Testing::default(),
            layout: super::ui::layout::Layout::for_window(window),
            focus: super::focus::Focus::default(),
            identity_map: Vec::new(),
            wall_handles: BTreeMap::new(),
            segment_footprints: Vec::new(),
            renderer,
            pipelines: PipelineReadiness::Preparing,
            worker: PreviewWorker::new()?,
            camera: Camera::default(),
            room_camera: None,
            ascent: None,
            guide_vertices: Vec::new(),
            models: ResidentModels::new(),
            objects: PickScene::default(),
            clock: PreviewClock::Still,
            play_mesh: None,
            play_floor: crate::engine::level::WalkableFloor::default(),
            play_doors: Arc::default(),
            pending_preview: None,
            published: None,
            upload_samples: Vec::new(),
            volume_guides: Vec::new(),
            horde_guides: Vec::new(),
            player_start: None,
            duct_guides: Vec::new(),
            room_handles: Vec::new(),
            navigation_coverage: Vec::new(),
            navigation_route: Vec::new(),
            navigation_start: None,
            navigation_goal: None,
            selected: None,
            selected_rooms: None,
            highlight_bounds: None,
            highlight_surfaces: Vec::new(),
            placement_marker: None,
            highlight_style: HighlightStyle::Diagnostic,
            size: DrawableSize::new(width, height),
            window_size: window.size(),
            drag: Drag::Idle,
            movement: Vec::new(),
            preview_mode: PreviewMode::Inspect,
            lighting: QualityLevel::DEFAULT,
            changing_lighting: false,
            uploading: false,
            editor_preview: EditorPreview::Document,
            frame_next: true,
            last_frame: Instant::now(),
            requested: None,
            preview_metrics: serde_json::json!({}),
        })
    }

    pub fn sync_window(&mut self, window: &Window) {
        let (width, height) = window.size_in_pixels();
        self.size = DrawableSize::new(width, height);
        self.window_size = window.size();
        self.layout = super::ui::layout::Layout::for_window(window);
    }
    pub const fn layout(&self) -> super::ui::layout::Layout {
        self.layout
    }
    pub fn contains_ui(&self, point: [f32; 2]) -> bool {
        self.layout.contains(point)
    }
    pub fn set_ui_images(&mut self, images: Vec<crate::engine::render::UiImage>) {
        self.renderer.set_ui_images(images);
    }

    pub const fn set_focus(&mut self, focus: super::focus::Focus) {
        self.focus = focus;
    }
    pub fn rebuild(&mut self, level: &LevelDef) {
        self.request_editor_preview(level, EditorPreview::Document);
    }

    pub fn rebuild_draft(&mut self, level: &LevelDef) {
        self.request_editor_preview(level, EditorPreview::Draft);
    }

    fn request_editor_preview(&mut self, level: &LevelDef, kind: EditorPreview) {
        let preview = self.editor_snapshot(level, kind);
        self.worker.request(
            preview,
            Preview::Edit {
                environment: self.environment_preview(),
                kind,
            },
            self.published,
        );
    }

    fn editor_snapshot(&mut self, level: &LevelDef, kind: EditorPreview) -> LevelDef {
        clear_admission_error(&mut self.preview_metrics);
        self.editor_preview = kind;
        self.segment_footprints = level
            .wall_segments
            .iter()
            .map(|wall| wall.frame().map(crate::engine::level::WallFrame::corners))
            .collect();
        self.wall_handles = level
            .walls
            .iter()
            .enumerate()
            .map(|(i, wall)| {
                (
                    ObjectId::Wall(i),
                    super::document::wall_edit::endpoints(wall),
                )
            })
            .chain(level.wall_segments.iter().enumerate().map(|(i, wall)| {
                (
                    ObjectId::WallSegment(i),
                    super::document::wall_edit::segment_endpoints(wall),
                )
            }))
            .collect();
        self.renderer.cancel_prepared_install();
        self.uploading = false;
        self.pending_preview = None;
        self.play_mesh = None;
        self.requested = Some(Instant::now());

        self.room_handles = level
            .rooms
            .iter()
            .map(|room| super::document::room_resize::Edge::ALL.map(|edge| edge.handle(room)))
            .collect();
        let (preview, identities) = self.focus.preview(level);
        self.volume_guides = overlay::volumes(&preview);
        if self.focus.isolated.is_none() {
            self.volume_guides.extend(overlay::ladder_volumes(&preview));
        }
        if !self.focus.hidden[3] && crate::engine::level::zombie_horde::enabled(level) {
            self.volume_guides
                .extend(overlay::horde_boards(level, |wall| {
                    self.focus.included(level, ObjectId::Wall(wall))
                }));
        }
        self.player_start = (!self.focus.hidden[3] && self.focus.isolated.is_none()).then(|| {
            (
                crate::game::spawn_position(level),
                level.spawn.yaw_degrees.to_radians(),
            )
        });
        self.update_horde_guides(level);
        self.duct_guides = super::tools::ducts::guides(level)
            .into_iter()
            .filter(|guide| self.focus.included(level, guide.id))
            .collect();
        if self.identity_map != identities || self.frame_next {
            self.published = None;
        }
        self.identity_map = identities;
        preview
    }

    pub fn update_horde_guides(&mut self, level: &LevelDef) {
        self.horde_guides = if self.focus.hidden[3] || self.focus.isolated.is_some() {
            Vec::new()
        } else {
            overlay::horde_spawns(level)
        };
    }

    pub const fn lighting_quality(&self) -> QualityLevel {
        self.lighting
    }

    pub fn cycle_lighting(&mut self) {
        let next = match self.lighting {
            QualityLevel::Low => QualityLevel::Medium,
            QualityLevel::Medium => QualityLevel::High,
            QualityLevel::High => QualityLevel::Ultra,
            QualityLevel::Ultra => QualityLevel::Low,
        };
        clear_admission_error(&mut self.preview_metrics);
        self.renderer.set_lighting_quality(next);
        self.changing_lighting = true;
    }

    fn advance_lighting(&mut self) {
        if self.changing_lighting && !self.uploading {
            match self.renderer.apply_frame_graphics() {
                Ok(true) => {
                    self.lighting = self.renderer.installed_identity().2;
                    self.changing_lighting = false;
                }
                Ok(false) => {}
                Err(error) => {
                    self.renderer.abort_graphics_request();
                    self.changing_lighting = false;
                    if let Some(metrics) = self.preview_metrics.as_object_mut() {
                        drop(
                            metrics
                                .insert("admission_error".into(), serde_json::Value::String(error)),
                        );
                    }
                }
            }
        }
    }

    pub const fn environment_preview(&self) -> bool {
        matches!(self.preview_mode, PreviewMode::Authored)
    }

    pub const fn set_environment_preview(&mut self, enabled: bool) {
        self.preview_mode = if enabled {
            PreviewMode::Authored
        } else {
            PreviewMode::Inspect
        };
    }

    pub fn highlight(&mut self, bounds: Option<Aabb>, surfaces: &[[[f32; 3]; 3]]) {
        self.highlight_bounds = bounds;
        self.highlight_surfaces.clear();
        self.highlight_surfaces.extend_from_slice(surfaces);
        self.placement_marker = None;
        self.highlight_style = HighlightStyle::Diagnostic;
    }

    pub fn highlight_placement(
        &mut self,
        marker: Option<Vec3>,
        bounds: Option<Aabb>,
        surfaces: &[[[f32; 3]; 3]],
    ) {
        self.highlight(bounds, surfaces);
        self.placement_marker = marker;
        self.highlight_style = HighlightStyle::Placement;
    }

    pub fn navigation_guides(
        &mut self,
        coverage: Vec<super::safety::navigation::Coverage>,
        route: &[Vec3],
        start: Option<Vec3>,
        goal: Option<Vec3>,
    ) {
        self.navigation_coverage = coverage;
        self.navigation_route.clear();
        self.navigation_route.extend_from_slice(route);
        self.navigation_start = start;
        self.navigation_goal = goal;
    }

    pub fn ray(&self, point: [f32; 2]) -> Option<(Vec3, Vec3)> {
        self.camera.ray(point, self.size)
    }

    pub fn floor_distance(&self, origin: Vec3, direction: Vec3) -> Option<f32> {
        picking::floor_distance(&self.objects.items, origin, direction)
    }

    /// Native verification still dispatches an ordinary screen click.
    pub fn project(&self, position: Vec3) -> Option<[f32; 2]> {
        let guide = overlay::Guides::new(
            self.camera.matrix(self.size),
            self.size,
            self.layout.viewport(),
            Vec::new(),
        );
        guide.project(position)
    }

    pub fn begin_room_preview(&mut self, bounds: Aabb) {
        let _previous = self.room_camera.get_or_insert(self.camera);
        self.frame_bounds(bounds);
        self.highlight_placement(None, Some(bounds), &[]);
    }

    pub fn preview_ascent(&mut self, bounds: Aabb, guide: AscentGuide) {
        let [x0, y0, z0] = bounds.min;
        let [x1, y1, z1] = bounds.max;
        let [entry, _, _, exit] = guide.path;
        self.begin_room_preview(Aabb {
            min: [
                x0.min(entry.x).min(exit.x) - 0.5,
                y0,
                z0.min(entry.z).min(exit.z) - 0.5,
            ],
            max: [
                x1.max(entry.x).max(exit.x) + 0.5,
                y1 + crate::engine::collision::PLAYER_HEIGHT,
                z1.max(entry.z).max(exit.z) + 0.5,
            ],
        });
        self.highlight_placement(None, Some(bounds), &[]);
        self.ascent = Some(guide);
    }

    pub fn end_room_preview(&mut self, cancel: bool) {
        self.ascent = None;
        if let Some(camera) = self.room_camera.take() {
            if cancel {
                self.camera = camera;
            }
            self.highlight(None, &[]);
        }
    }

    pub fn frame_bounds(&mut self, bounds: Aabb) {
        self.camera.frame(bounds);
    }

    pub fn select(&mut self, selected: Option<ObjectId>) {
        self.selected_rooms = None;
        self.selected = selected;
    }

    pub const fn target(&self) -> [f32; 3] {
        self.camera.target.to_array()
    }

    pub fn object_count(&self) -> usize {
        self.objects.items.len()
    }

    pub fn status(&self) -> Option<&str> {
        self.current_error().map(|failure| match failure {
            ViewportError::Backend(error) | ViewportError::Request(error) => error,
        })
    }

    pub(super) fn status_text<'a>(&self, message: &'a str) -> Cow<'a, str> {
        status_text(message, self.current_error())
    }

    fn current_error(&self) -> Option<ViewportError<'_>> {
        match &self.pipelines {
            PipelineReadiness::Failed(error) => Some(error.as_str()),
            PipelineReadiness::Preparing | PipelineReadiness::Ready => None,
        }
        .or_else(|| self.renderer.fatal_error())
        .map(ViewportError::Backend)
        .or_else(|| {
            self.worker
                .error()
                .or_else(|| admission_error(&self.preview_metrics))
                .map(ViewportError::Request)
        })
    }

    pub fn retire_startup_pipelines(&mut self) -> bool {
        self.worker.cancel();
        self.renderer.cancel_prepared_install();
        self.renderer.retire_startup_pipelines()
    }

    pub const fn is_preparing(&self) -> bool {
        matches!(self.pipelines, PipelineReadiness::Preparing)
            || self.uploading
            || self.changing_lighting
            || self.worker.is_preparing()
    }

    pub(super) fn editing_scene_ready(&self) -> bool {
        self.play_mesh.is_some()
            && !self.runtime_active()
            && !self.runtime_preparing()
            && self.status().is_none()
    }

    pub(super) fn document_scene_ready(&self) -> bool {
        self.editor_preview == EditorPreview::Document && self.editing_scene_ready()
    }

    pub(super) fn placement_model(
        &self,
        path: &str,
    ) -> Result<Arc<crate::engine::props::LoadedPropAsset>, String> {
        self.resident_model(path).map_or_else(
            || crate::engine::props::PropAssets::load_default().resolve(path),
            Ok,
        )
    }

    pub(super) fn resident_model(
        &self,
        path: &str,
    ) -> Option<Arc<crate::engine::props::LoadedPropAsset>> {
        if !self.document_scene_ready() {
            return None;
        }
        self.models.get(path)?.upgrade()
    }

    pub fn capture(&mut self, path: &std::path::Path) -> Result<(), String> {
        use std::io::Write;
        let image = self.renderer.capture_default_framebuffer()?;
        let bytes = crate::engine::materials::encode_png(&image)?;
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)
            .map_err(|error| format!("Cannot create capture {}: {error}", path.display()))?;
        file.write_all(&bytes)
            .and_then(|()| file.sync_all())
            .map_err(|error| format!("Cannot write capture {}: {error}", path.display()))
    }

    pub fn frame_selected(&mut self) {
        if let Some(bounds) = self.selected_bounds() {
            self.camera.frame(bounds);
        } else {
            self.frame_all();
        }
    }

    pub fn frame_all(&mut self) {
        if !self.editing_scene_ready() {
            self.frame_next = true;
            return;
        }
        let bounds = self
            .objects
            .items
            .iter()
            .fold(Aabb::EMPTY, |bounds, object| {
                bounds.union(&self.objects.bounds(object))
            });
        self.camera.frame(bounds);
    }

    pub const fn frame_next_preview(&mut self) {
        self.frame_next = true;
    }

    pub fn cancel_navigation(&mut self) {
        self.drag = Drag::Idle;
        self.movement.clear();
    }

    /// A release belongs to the camera that captured the press, even when the
    /// pointer has crossed a panel or a tool has taken keyboard focus.
    #[expect(
        clippy::rest_pattern_accessible_field,
        reason = "Only the released key or button identifies the captured camera input."
    )]
    pub(super) fn release_navigation(&mut self, event: &Event) {
        if self.drag == Drag::Idle {
            return;
        }
        if let Event::KeyUp {
            keycode: Some(key), ..
        } = event
        {
            self.movement.retain(|pressed| pressed != key);
        } else if let Event::MouseButtonUp { mouse_btn, .. } = event
            && matches!(
                (self.drag, *mouse_btn),
                (Drag::Orbit, MouseButton::Right) | (Drag::Pan, MouseButton::Middle)
            )
        {
            self.cancel_navigation();
        }
    }

    pub(super) fn selected_bounds(&self) -> Option<Aabb> {
        if !self.editing_scene_ready() {
            return None;
        }
        self.objects
            .items
            .iter()
            .find(|object| Some(object.id) == self.selected)
            .map(|object| self.objects.bounds(object))
    }

    pub fn verification_view(&mut self, eye: [f32; 3], yaw: f32, pitch: f32) -> Result<(), String> {
        self.camera.set_pose(crate::game::session::spawn::Pose::new(
            Vec3::from_array(eye),
            yaw.to_radians(),
            pitch.to_radians(),
        )?);
        Ok(())
    }

    pub fn play_camera(&self) -> Result<crate::game::session::spawn::Pose, String> {
        let view = self.camera.render_camera();
        crate::game::session::spawn::Pose::new(view.position, self.camera.yaw, self.camera.pitch)
    }

    pub fn play_floor(&self, point: [f32; 2]) -> Result<Vec3, String> {
        self.pick_walkable_floor(point)
            .map_err(|error| format!("Play here: {error}"))
    }

    pub fn pick_walkable_floor(&self, point: [f32; 2]) -> Result<Vec3, &'static str> {
        if !self.editing_scene_ready() {
            return Err("wait for the current scene preview");
        }
        let ray = self.ray(point).ok_or("no scene ray")?;
        picking::play_floor_hit(
            self.play_mesh.as_deref().ok_or("scene is not ready")?,
            &self.objects,
            &self.play_floor,
            &self.play_doors,
            ray,
        )
        .ok_or("click a visible floor; walls, doors and props block the pick")
    }

    pub fn wall_picking(&self) -> Option<WallPicking> {
        if !self.document_scene_ready() {
            return None;
        }
        Some(WallPicking {
            mesh: Arc::clone(self.play_mesh.as_ref()?),
            objects: self.objects.clone(),
            doors: Arc::clone(&self.play_doors),
            floor: self.play_floor.clone(),
        })
    }

    pub fn pick(&self, point: [f32; 2]) -> Option<ObjectId> {
        if !self.editing_scene_ready() {
            return None;
        }
        let (origin, direction) = self.camera.ray(point, self.size)?;
        self.objects
            .items
            .iter()
            .filter(|object| {
                self.selected_rooms.is_none()
                    || (direction.y < 0.0 && matches!(object.id, ObjectId::Room(_)))
            })
            .filter_map(|object| {
                self.objects
                    .distance(object, origin, direction)
                    .map(|distance| (object.id, distance))
            })
            .min_by(|first, second| first.1.total_cmp(&second.1))
            .map(|(id, _)| id)
    }

    pub fn room_edge_handles(&self) -> Vec<[[f32; 2]; 2]> {
        let Some(ObjectId::Room(index)) = self.selected else {
            return Vec::new();
        };
        let Some(handles) = self.room_handles.get(index) else {
            return Vec::new();
        };
        handles
            .iter()
            .zip(super::document::room_resize::Edge::ALL)
            .filter_map(|(point, edge)| {
                let mut end = *point;
                *end.get_mut(edge.axis())? += 1.0;
                Some([
                    self.project(Vec3::from_array(*point))?,
                    self.project(Vec3::from_array(end))?,
                ])
            })
            .collect()
    }
    pub fn wall_endpoint_handles(&self) -> Vec<[f32; 2]> {
        let Some(id) = self.selected else {
            return Vec::new();
        };
        self.wall_handles
            .get(&id)
            .into_iter()
            .flatten()
            .filter_map(|p| self.project(Vec3::from_array(*p)))
            .collect()
    }
    pub fn axis_handles(&self) -> Vec<[[f32; 2]; 2]> {
        let Some(bounds) = self.selected_bounds() else {
            return Vec::new();
        };
        let centre = Vec3::from_array(bounds.centre());
        [Vec3::X, Vec3::Y, Vec3::Z]
            .into_iter()
            .filter_map(|axis| {
                Some([
                    self.project(centre)?,
                    self.project(Vec3::new(
                        centre.x + axis.x,
                        centre.y + axis.y,
                        centre.z + axis.z,
                    ))?,
                ])
            })
            .collect()
    }

    pub const fn presentation_mode(&self) -> &'static str {
        self.renderer.presentation_mode()
    }

    pub(crate) fn globe_sample(&self) -> (u32, Option<[f32; 3]>) {
        self.renderer.globe_sample()
    }

    pub fn worker_snapshot(&self) -> serde_json::Value {
        self.worker.resource_snapshot()
    }

    pub const fn preview_metrics(&self) -> &serde_json::Value {
        &self.preview_metrics
    }

    fn accept_update(&mut self, update: preview::Update) -> bool {
        match update {
            preview::Update::Scene { preview, stamp } => self.start_preview(*preview, stamp),
            preview::Update::Lighting {
                level,
                stamp,
                mut metrics,
            } => {
                let started = Instant::now();
                match self.renderer.relight_editor(*level) {
                    Ok(mesh) => self.play_mesh = Some(mesh),
                    Err(error) => {
                        self.published = None;
                        self.reject_preview(&error);
                        return false;
                    }
                }
                self.published = Some(stamp);
                if let Some(data) = metrics.as_object_mut() {
                    drop(data.insert(
                        "lighting_update_ms".into(),
                        serde_json::json!(started.elapsed().as_secs_f64() * 1000.0_f64),
                    ));
                    if let Some(requested) = self.requested.take() {
                        drop(data.insert(
                            "request_to_ready_ms".into(),
                            serde_json::json!(requested.elapsed().as_secs_f64() * 1000.0_f64),
                        ));
                    }
                }
                self.preview_metrics = metrics;
                true
            }
        }
    }

    fn start_preview(
        &mut self,
        preview: preview::PreparedPreview,
        stamp: Option<preview::Stamp>,
    ) -> bool {
        let is_test = preview.test.is_some();
        let admission_started = Instant::now();
        let mesh = std::sync::Arc::clone(&preview.build.mesh);
        let models = if is_test {
            ResidentModels::new()
        } else {
            preview.assets.resident_handles().collect()
        };
        let admitted = match self.renderer.admit_prepared(
            &preview.loaded,
            preview.build,
            preview.assets,
            preview.geometry,
        ) {
            Ok(world) => world,
            Err(error) => {
                self.reject_preview(&error.to_string());
                return false;
            }
        };
        let admission_ms = admission_started.elapsed().as_secs_f64() * 1_000.0_f64;
        self.preview_metrics = preview.metrics;
        let setup_started = Instant::now();
        let objects = (!is_test).then(|| {
            let remap: std::collections::BTreeMap<_, _> =
                self.identity_map.iter().copied().collect();
            preview
                .objects
                .into_iter()
                .filter_map(|mut object| {
                    object.id = *remap.get(&object.id)?;
                    Some(object)
                })
                .collect()
        });
        self.pending_preview = Some(PreviewCommit {
            models,
            stamp,
            mesh,
            floor: crate::engine::level::WalkableFloor::from_level(&preview.loaded.level),
            doors: crate::engine::door::Doors::from_level(&preview.loaded.level).colliders(),
            objects,
            clock: PreviewClock::for_scene(&preview.loaded.level, preview.float_count),
        });
        self.upload_samples.clear();
        admitted.install(preview.characters, false);
        if preview.float_count != 0 {
            self.renderer
                .set_prepared_floating_props(preview.float_count);
        }
        // Renderer admission and picking are done borrowing this snapshot.
        self.testing.pending = preview
            .test
            .map(|test| Box::new((test, preview.loaded.level)));
        self.renderer.set_prepared_caustics(preview.caustics);
        if let Some(metrics) = self.preview_metrics.as_object_mut() {
            drop(metrics.insert("admission_ms".into(), serde_json::json!(admission_ms)));
            drop(metrics.insert(
                "install_setup_ms".into(),
                serde_json::json!(setup_started.elapsed().as_secs_f64() * 1_000.0_f64),
            ));
        }
        self.uploading = true;
        true
    }

    fn reject_preview(&mut self, error: &str) {
        self.renderer.abort_graphics_request();
        self.pending_preview = None;
        self.uploading = false;
        self.requested = None;
        self.testing.pending = None;
        if self.runtime_preparing() {
            self.testing.pose = None;
            self.testing.failure = Some(error.to_owned());
        } else if let Some(metrics) = self.preview_metrics.as_object_mut() {
            drop(metrics.insert("admission_error".into(), serde_json::json!(error)));
        }
    }

    fn poll_preview(&mut self) -> bool {
        self.worker.dispatch_pending();
        let ready = match self.renderer.prepare_startup_pipelines() {
            Ok(ready) => ready,
            Err(error) => {
                self.worker.cancel();
                drop(self.worker.poll(true));
                self.pipelines = PipelineReadiness::Failed(error);
                return false;
            }
        };
        self.pipelines = if ready {
            PipelineReadiness::Ready
        } else {
            PipelineReadiness::Preparing
        };
        self.worker
            .poll(ready)
            .is_none_or(|update| self.accept_update(update))
    }

    pub(super) const fn absolute_pointer(&self) -> bool {
        matches!(self.drag, Drag::Idle)
    }

    pub(super) fn animating(&self) -> bool {
        self.environment_preview() || !self.movement.is_empty() || self.drag != Drag::Idle
    }

    pub(super) fn update(&mut self, audio: &mut crate::engine::audio::AudioSystem) -> bool {
        let _resized = self.renderer.set_drawable_size(self.size);
        if !self.poll_preview() {
            return false;
        }
        self.advance_upload();
        self.advance_lighting();
        let now = Instant::now();
        let delta = now.duration_since(self.last_frame).as_secs_f32().min(0.05);
        self.last_frame = now;
        self.advance_test(delta, audio);
        if self.testing.session.is_none() {
            self.advance_camera(delta);
            if self.clock != PreviewClock::Still
                && self.environment_preview()
                && self.editing_scene_ready()
            {
                let _update = self.renderer.update_dynamic(delta);
                if self.clock == PreviewClock::FloatingProps {
                    self.objects.sync_floats(&self.renderer);
                }
            }
        }
        self.testing.failure.is_none()
    }

    pub fn draw(
        &mut self,
        window: &Window,
        ui: &mut Vec<Vertex>,
        workspace: Option<[f32; 4]>,
        grid_floor: Option<f32>,
    ) -> bool {
        if let Some(session) = &self.testing.session {
            let camera = session.camera();
            self.renderer.render_scene(camera);
            session.append_board_repair_preview(ui, &camera, self.size, self.layout);
            self.renderer.render_ui(ui);
            return self.renderer.present(window);
        }
        self.renderer.render_workspace(
            self.camera.render_camera(),
            workspace,
            !self.environment_preview(),
        );
        let mut guides = overlay::Guides::new(
            self.camera.matrix(self.size),
            self.size,
            self.layout.viewport(),
            std::mem::take(&mut self.guide_vertices),
        );
        if let Some(floor) = grid_floor {
            guides.grid(&self.camera, floor);
        }
        guides.navigation(
            &self.navigation_coverage,
            &self.navigation_route,
            self.navigation_start,
            self.navigation_goal,
        );
        for guide in &self.volume_guides {
            guides.volume(guide);
        }
        if let Some((eye, yaw)) = self.player_start {
            guides.player_start(eye, yaw);
        }
        for guide in &self.horde_guides {
            guides.horde_spawn(guide);
        }
        if let Some(bounds) = self.selected_bounds() {
            if let Some(ObjectId::WallSegment(index)) = self.selected
                && let Some(Some(corners)) = self.segment_footprints.get(index)
            {
                guides.wall_selection(bounds, corners);
            } else {
                guides.selection(bounds);
            }
        }
        if let Some(rooms) = &self.selected_rooms {
            for &index in rooms {
                if let Some(handles) = self.room_handles.get(index) {
                    guides.selected_floor(handles);
                }
            }
        }
        self.draw_handles(&mut guides);
        if let Some(bounds) = self.highlight_bounds {
            guides.diagnostic(
                bounds,
                &self.highlight_surfaces,
                matches!(self.highlight_style, HighlightStyle::Placement),
            );
        }
        if let Some(marker) = self.placement_marker {
            guides.landing_marker(marker);
        }
        if let Some(ascent) = &self.ascent {
            guides.ascent(ascent);
        }
        let mut vertices = guides.finish();
        vertices.extend_from_slice(ui);
        self.renderer.render_ui(&vertices);
        self.guide_vertices = vertices;
        self.renderer.present(window)
    }

    fn advance_upload(&mut self) {
        if self.uploading {
            let upload_started = Instant::now();
            let finished = match self.renderer.advance_prepared_install(|| Ok(())) {
                Ok(committed) => committed,
                Err(error) => {
                    self.reject_preview(&error);
                    return;
                }
            };
            let blocked_ms = upload_started.elapsed().as_secs_f64() * 1_000.0_f64;
            if self.upload_samples.len() < 4096 {
                self.upload_samples.push(blocked_ms);
            }
            let old = self
                .preview_metrics
                .get("max_upload_handler_ms")
                .and_then(serde_json::Value::as_f64)
                .unwrap_or(0.0_f64);
            if let Some(metrics) = self.preview_metrics.as_object_mut() {
                drop(metrics.insert(
                    "max_upload_handler_ms".into(),
                    serde_json::json!(old.max(blocked_ms)),
                ));
            }
            if finished {
                self.uploading = false;
                if let Some(preview) = self.pending_preview.take() {
                    self.published = preview.stamp;
                    self.models = preview.models;
                    if let Some(objects) = preview.objects {
                        self.play_mesh = Some(preview.mesh);
                        self.play_floor = preview.floor;
                        self.play_doors = preview.doors.into();
                        self.objects = PickScene::new(objects);
                        self.clock = preview.clock;
                        if self.clock == PreviewClock::FloatingProps {
                            self.objects.sync_floats(&self.renderer);
                        }
                        if self.frame_next {
                            self.frame_next = false;
                            self.frame_all();
                        }
                    } else {
                        // The staged test actually replaced the resident editor scene.
                        self.play_mesh = None;
                    }
                }
                self.upload_samples.sort_by(f64::total_cmp);
                if let Some(metrics) = self.preview_metrics.as_object_mut() {
                    let index = self
                        .upload_samples
                        .len()
                        .saturating_sub(1)
                        .saturating_mul(95)
                        / 100;
                    drop(metrics.insert(
                        "p95_upload_handler_ms".into(),
                        serde_json::json!(self.upload_samples.get(index)),
                    ));
                    drop(metrics.insert(
                        "upload_handler_samples".into(),
                        serde_json::json!(self.upload_samples.len()),
                    ));
                }
                if let Some(requested) = self.requested.take()
                    && let Some(metrics) = self.preview_metrics.as_object_mut()
                {
                    drop(metrics.insert(
                        "request_to_ready_ms".into(),
                        serde_json::json!(requested.elapsed().as_secs_f64() * 1_000.0_f64),
                    ));
                }
            }
        }
    }

    fn draw_handles(&self, guides: &mut overlay::Guides) {
        for duct in &self.duct_guides {
            if Some(duct.id) == self.selected {
                guides.duct_ports(&duct.ports);
            }
        }

        if let Some(ObjectId::Room(index)) = self.selected
            && let Some(handles) = self.room_handles.get(index)
        {
            guides.room_edges(handles);
        }
        if let Some(id) = self.selected
            && let Some(handles) = self.wall_handles.get(&id)
        {
            guides.wall_ends(handles);
        }
    }
    fn advance_camera(&mut self, seconds: f32) {
        let value = |positive, negative| {
            f32::from(u8::from(self.movement.contains(&positive)))
                - f32::from(u8::from(self.movement.contains(&negative)))
        };
        self.camera.fly(
            Vec3::new(
                value(Keycode::D, Keycode::A),
                value(Keycode::E, Keycode::Q),
                value(Keycode::W, Keycode::S),
            ),
            seconds,
        );
    }

    fn within(&self, x: f32, y: f32) -> bool {
        super::ui::layout::window_to_ui(self.size, self.window_size, [x, y])
            .is_some_and(|point| self.layout.contains(point))
    }

    #[expect(
        clippy::rest_pattern_accessible_field,
        reason = "An active camera gesture uses only the relative movement."
    )]
    pub(super) fn drag_camera(&mut self, event: &Event) -> bool {
        let Event::MouseMotion { xrel, yrel, .. } = event else {
            return false;
        };
        match self.drag {
            Drag::Orbit => self.camera.orbit([*xrel, *yrel]),
            Drag::Pan => self.camera.pan([*xrel, *yrel]),
            Drag::Idle => return false,
        }
        true
    }

    #[expect(
        clippy::rest_pattern_accessible_field,
        reason = "SDL event timestamps, device identities and unused coordinates do not affect editor navigation."
    )]
    pub fn handle_event(&mut self, event: &Event) -> bool {
        if let Event::KeyDown {
            keycode: Some(Keycode::F),
            repeat: false,
            ..
        } = event
        {
            self.frame_selected();
            return true;
        }
        if let Event::MouseButtonDown {
            mouse_btn, x, y, ..
        } = event
            && self.within(*x, *y)
        {
            if *mouse_btn == MouseButton::Right {
                self.movement.clear();
                self.drag = Drag::Orbit;
                return true;
            }
            if *mouse_btn == MouseButton::Middle {
                self.movement.clear();
                self.drag = Drag::Pan;
                return true;
            }
        }
        if let Event::MouseWheel {
            y,
            direction,
            mouse_x,
            mouse_y,
            ..
        } = event
            && self.within(*mouse_x, *mouse_y)
        {
            self.camera
                .zoom(if *direction == MouseWheelDirection::Flipped {
                    -*y
                } else {
                    *y
                });
            return true;
        }
        if let Event::KeyDown {
            keycode: Some(key), ..
        } = event
            && self.drag == Drag::Orbit
            && movement_key(*key)
        {
            if !self.movement.contains(key) {
                self.movement.push(*key);
            }
            return true;
        }
        false
    }
}

const fn movement_key(key: Keycode) -> bool {
    matches!(
        key,
        Keycode::W | Keycode::A | Keycode::S | Keycode::D | Keycode::Q | Keycode::E
    )
}
