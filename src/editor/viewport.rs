//! The editor's shared-engine viewport and its camera/input policy.

pub(super) struct BakeOverlay<'a> {
    pub live: &'a crate::map_compiler::activity::Activity,
    pub level: &'a LevelDef,
    pub focus: &'a super::focus::Focus,
}

mod camera;
mod overlay;
mod picking;
pub(super) mod preview;
mod test_runtime;

use std::{borrow::Cow, sync::Arc, time::Instant};

use glam::Vec3;
use sdl3::event::Event;
use sdl3::keyboard::Keycode;
use sdl3::mouse::{MouseButton, MouseWheelDirection};
use sdl3::video::Window;

use camera::Camera;
use picking::PickObject;
pub(super) use picking::WallPicking;
use preview::{Preview, PreviewWorker};
pub(super) use test_runtime::TestReturn;

use super::document::ObjectId;
use crate::engine::level::LevelDef;
use crate::engine::quality::{LightmapQuality, QualityLevel, ReflectionQuality};
use crate::engine::render::{DrawableSize, Renderer, Vertex};
use crate::engine::spatial::Aabb;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Drag {
    Idle,
    Orbit,
    Pan,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum LocalPreview {
    Inactive,
    Pending,
    Ready,
    Invalidated,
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
            if message.strip_prefix(super::play_here::TEST_STOPPED_PREFIX) == Some(error) =>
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

struct PreviewCommit {
    mesh: std::sync::Arc<crate::engine::render::LevelMesh>,
    floor: crate::engine::level::WalkableFloor,
    doors: Vec<crate::engine::collision::DoorCollider>,
    objects: Option<Vec<PickObject>>,
    local_preview: LocalPreview,
}

enum HighlightStyle {
    Diagnostic,
    BakeSample,
    Placement,
}

pub(super) struct Viewport {
    testing: test_runtime::Testing,
    layout: super::layout::Layout,
    focus: super::focus::Focus,
    identity_map: Vec<(ObjectId, ObjectId)>,
    wall_handles: Vec<[[f32; 3]; 2]>,
    renderer: Renderer,
    pipelines: PipelineReadiness,
    worker: PreviewWorker,
    camera: Camera,
    objects: Arc<[PickObject]>,
    play_mesh: Option<std::sync::Arc<crate::engine::render::LevelMesh>>,
    play_floor: crate::engine::level::WalkableFloor,
    play_doors: Arc<[crate::engine::collision::DoorCollider]>,
    pending_preview: Option<PreviewCommit>,
    upload_samples: Vec<f64>,
    volume_guides: Vec<overlay::VolumeGuide>,
    horde_guides: Vec<overlay::HordeGuide>,
    duct_guides: Vec<super::ducts::Guide>,
    room_handles: Vec<[[f32; 3]; 4]>,
    navigation_coverage: Vec<super::navigation::Coverage>,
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
    local_preview: LocalPreview,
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
        renderer.set_lighting_quality(QualityLevel::Low);
        renderer.set_lightmap_quality(LightmapQuality::Off);
        renderer.set_reflection_quality(ReflectionQuality::Off);
        renderer.set_bloom_enabled(false);
        renderer.set_visual_style(0.0, 0.0);
        renderer.set_texture_filtering("high");
        let interval = renderer.set_swap_interval(!performance_test);
        if performance_test && interval != 0_i32 {
            return Err("Editor performance testing requires Immediate presentation, unsupported by this surface".into());
        }
        let (width, height) = window.size_in_pixels();
        Ok(Self {
            testing: test_runtime::Testing::default(),
            layout: super::layout::Layout::for_window(window),
            focus: super::focus::Focus::default(),
            identity_map: Vec::new(),
            wall_handles: Vec::new(),
            renderer,
            pipelines: PipelineReadiness::Preparing,
            worker: PreviewWorker::new()?,
            camera: Camera::default(),
            objects: Arc::default(),
            play_mesh: None,
            play_floor: crate::engine::level::WalkableFloor::default(),
            play_doors: Arc::default(),
            pending_preview: None,
            upload_samples: Vec::new(),
            volume_guides: Vec::new(),
            horde_guides: Vec::new(),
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
            local_preview: LocalPreview::Inactive,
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
        self.layout = super::layout::Layout::for_window(window);
    }
    pub const fn layout(&self) -> super::layout::Layout {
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
            },
        );
    }

    fn editor_snapshot(&mut self, level: &LevelDef, kind: EditorPreview) -> LevelDef {
        clear_admission_error(&mut self.preview_metrics);
        self.editor_preview = kind;
        if self.local_preview != LocalPreview::Inactive {
            self.local_preview = LocalPreview::Invalidated;
        }
        self.wall_handles = level
            .walls
            .iter()
            .map(super::document::wall_edit::endpoints)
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
        if !self.focus.hidden[3] && crate::engine::level::zombie_horde::enabled(level) {
            self.volume_guides
                .extend(overlay::horde_boards(level, |wall| {
                    self.focus.included(level, ObjectId::Wall(wall))
                }));
        }
        self.update_horde_guides(level);
        self.duct_guides = super::ducts::guides(level)
            .into_iter()
            .filter(|guide| self.focus.included(level, guide.id))
            .collect();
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

    pub fn start_local_preview(&mut self, level: &LevelDef, scope: [f32; 4]) {
        // Scope never inherits isolation: outside lights and blockers remain visible to transport.
        self.set_environment_preview(true);
        let preview = self.editor_snapshot(level, EditorPreview::Document);
        self.local_preview = LocalPreview::Pending;
        self.worker.request(preview, Preview::LocalLighting(scope));
    }

    pub fn local_progress(&self) -> Option<String> {
        match self.local_preview {
            LocalPreview::Inactive => None,
            LocalPreview::Pending => Some(if self.worker.is_preparing() {
                self.worker.progress.label()
            } else if self.uploading {
                "Uploading preview".into()
            } else {
                "Preview failed / clear and retry / see status".into()
            }),
            LocalPreview::Ready => Some(if self.uploading {
                "Uploading local preview".into()
            } else {
                "Ready / edit invalidates / no final export or cache writes".into()
            }),
            LocalPreview::Invalidated => {
                Some("Stale preview invalidated / refreshing authoring view".into())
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

    pub(super) fn frame_bake_sample(
        &mut self,
        position: [f32; 3],
        triangle: Option<[[f32; 3]; 3]>,
    ) {
        let bounds = Aabb {
            min: position.map(|v| v - 0.14),
            max: position.map(|v| v + 0.14),
        };
        self.cancel_navigation();
        self.highlight(Some(bounds), triangle.as_slice());
        self.highlight_style = HighlightStyle::BakeSample;
        self.frame_bounds(bounds);
    }

    pub(super) fn clear_bake_marker(&mut self) {
        if matches!(self.highlight_style, HighlightStyle::BakeSample) {
            self.highlight(None, &[]);
        }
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
        coverage: Vec<super::navigation::Coverage>,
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
        picking::floor_distance(&self.objects, origin, direction)
    }

    /// Native verification still dispatches an ordinary screen click.
    pub fn project(&self, position: Vec3) -> Option<[f32; 2]> {
        let guide = overlay::Guides::new(
            self.camera.matrix(self.size),
            self.size,
            self.layout.viewport(),
        );
        guide.project(position)
    }

    pub(super) fn surface_owner(&self, triangle: [[f32; 3]; 3]) -> Option<ObjectId> {
        let mut matches = self
            .objects
            .iter()
            .filter(|object| object.matches_surface(triangle));
        let object = matches.next()?;
        matches.next().is_none().then_some(object.id)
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
        self.objects.len()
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
            .iter()
            .fold(Aabb::EMPTY, |bounds, object| bounds.union(&object.bounds));
        self.camera.frame(bounds);
    }

    pub const fn frame_next_preview(&mut self) {
        self.frame_next = true;
    }

    pub fn cancel_navigation(&mut self) {
        self.drag = Drag::Idle;
        self.movement.clear();
    }

    pub(super) fn selected_bounds(&self) -> Option<Aabb> {
        self.objects
            .iter()
            .find(|object| Some(object.id) == self.selected)
            .map(|object| object.bounds)
    }

    pub fn verification_view(&mut self, eye: [f32; 3], yaw: f32, pitch: f32) -> Result<(), String> {
        self.camera.set_pose(crate::game::play_spawn::Pose::new(
            Vec3::from_array(eye),
            yaw.to_radians(),
            pitch.to_radians(),
        )?);
        Ok(())
    }

    pub fn play_camera(&self) -> Result<crate::game::play_spawn::Pose, String> {
        let view = self.camera.render_camera();
        crate::game::play_spawn::Pose::new(view.position, self.camera.yaw, self.camera.pitch)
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
            objects: Arc::clone(&self.objects),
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
            .iter()
            .filter(|object| {
                self.selected_rooms.is_none()
                    || (direction.y < 0.0 && matches!(object.id, ObjectId::Room(_)))
            })
            .filter_map(|object| {
                object
                    .distance(origin, direction)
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
        let Some(ObjectId::Wall(i)) = self.selected else {
            return Vec::new();
        };
        self.wall_handles
            .get(i)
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

    fn start_preview(&mut self, preview: preview::PreparedPreview) -> bool {
        let is_test = preview.test.is_some();
        let admission_started = Instant::now();
        if let Err(error) = self.renderer.check_prepared_atlas(&preview.build) {
            self.reject_preview(&error);
            return false;
        }
        let mesh = std::sync::Arc::clone(&preview.build.mesh);
        self.renderer
            .set_lightmap_quality(if preview.build.lightmaps.is_some() {
                LightmapQuality::Full
            } else {
                LightmapQuality::Off
            });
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
        let local_preview = if preview
            .metrics
            .get("local_preview")
            .is_some_and(serde_json::Value::is_array)
        {
            LocalPreview::Ready
        } else {
            LocalPreview::Inactive
        };
        let admission_ms = admission_started.elapsed().as_secs_f64() * 1_000.0_f64;
        self.preview_metrics = preview.metrics;
        let setup_started = Instant::now();
        let objects = (!is_test).then(|| {
            preview
                .objects
                .into_iter()
                .filter_map(|mut object| {
                    object.id = self
                        .identity_map
                        .iter()
                        .find(|(filtered, _)| *filtered == object.id)?
                        .1;
                    Some(object)
                })
                .collect()
        });
        self.pending_preview = Some(PreviewCommit {
            mesh,
            floor: crate::engine::level::WalkableFloor::from_level(&preview.loaded.level),
            doors: crate::engine::door::Doors::from_level(&preview.loaded.level).colliders(),
            objects,
            local_preview,
        });
        self.upload_samples.clear();
        admitted.install_precompiled(
            preview.characters,
            false,
            crate::engine::package::world::ProbeCaptures::default(),
        );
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
            .is_none_or(|preview| self.start_preview(preview))
    }

    pub fn draw(
        &mut self,
        window: &Window,
        ui: &mut Vec<Vertex>,
        audio: &mut crate::engine::audio::AudioSystem,
        workspace: Option<[f32; 4]>,
        grid_floor: Option<f32>,
        activity: Option<BakeOverlay<'_>>,
    ) -> bool {
        let (width, height) = window.size_in_pixels();
        self.size = DrawableSize::new(width, height);
        self.window_size = window.size();
        self.layout = super::layout::Layout::for_window(window);
        let _resized = self.renderer.set_drawable_size(self.size);
        if !self.poll_preview() {
            return false;
        }
        self.advance_upload();
        let now = Instant::now();
        let delta = now.duration_since(self.last_frame).as_secs_f32().min(0.05);
        self.last_frame = now;
        self.advance_test(delta, audio);
        if self.testing.failure.is_some() {
            return false;
        }
        if let Some(session) = &self.testing.session {
            let camera = session.camera();
            self.renderer.render_scene(camera);
            session.append_board_repair_preview(ui, &camera, self.size, self.layout);
            self.renderer.render_ui(ui);
            return self.renderer.present(window);
        }
        self.advance_camera(delta);
        self.renderer
            .render_workspace(self.camera.render_camera(), workspace);
        let mut guides = overlay::Guides::new(
            self.camera.matrix(self.size),
            self.size,
            self.layout.viewport(),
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
        for guide in &self.horde_guides {
            guides.horde_spawn(guide);
        }
        if let Some(active) = activity.filter(|_| self.document_scene_ready()) {
            guides.baking(&active);
        }
        if let Some(bounds) = self.selected_bounds() {
            guides.selection(bounds);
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
        let mut vertices = guides.finish();
        vertices.extend_from_slice(ui);
        self.renderer.render_ui(&vertices);
        self.renderer.present(window)
    }

    fn advance_upload(&mut self) {
        if self.uploading {
            let upload_started = Instant::now();
            let finished = match self.renderer.advance_prepared_install() {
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
                    if let Some(objects) = preview.objects {
                        self.play_mesh = Some(preview.mesh);
                        self.play_floor = preview.floor;
                        self.play_doors = preview.doors.into();
                        self.local_preview = preview.local_preview;
                        self.objects = objects.into();
                        if self.frame_next {
                            self.frame_next = false;
                            self.frame_all();
                        }
                    } else {
                        // The staged test actually replaced the resident editor scene.
                        self.play_mesh = None;
                        self.local_preview = LocalPreview::Inactive;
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
        if let Some(ObjectId::Wall(index)) = self.selected
            && let Some(handles) = self.wall_handles.get(index)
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
        super::layout::window_to_ui(self.size, self.window_size, [x, y])
            .is_some_and(|point| self.layout.contains(point))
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
                self.drag = Drag::Orbit;
                return true;
            }
            if *mouse_btn == MouseButton::Middle {
                self.drag = Drag::Pan;
                return true;
            }
        }
        if let Event::MouseButtonUp { mouse_btn, .. } = event {
            if *mouse_btn == MouseButton::Right {
                let handled = self.drag == Drag::Orbit;
                if handled {
                    self.drag = Drag::Idle;
                }
                self.movement.clear();
                return handled;
            }
            if *mouse_btn == MouseButton::Middle {
                let handled = self.drag == Drag::Pan;
                if handled {
                    self.drag = Drag::Idle;
                }
                return handled;
            }
        }
        if let Event::MouseMotion { xrel, yrel, .. } = event {
            if self.drag == Drag::Orbit {
                self.camera.orbit([*xrel, *yrel]);
                return true;
            }
            if self.drag == Drag::Pan {
                self.camera.pan([*xrel, *yrel]);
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
        if let Event::KeyUp {
            keycode: Some(key), ..
        } = event
            && self.movement.contains(key)
        {
            self.movement.retain(|pressed| pressed != key);
            return true;
        }
        if let Event::Window {
            win_event: sdl3::event::WindowEvent::FocusLost,
            ..
        } = event
        {
            self.cancel_navigation();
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
