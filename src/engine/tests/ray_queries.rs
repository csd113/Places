//! The device-independent oracle always checks mask semantics, geometry and
//! shader composition. The native audit can additionally read the same cases
//! back from the installed adapter without making CI depend on a display.

use crate::engine::lighting::posed_topology::{Node, Topology, Triangle};
use crate::engine::lighting::transport::tracing::bodies::{Instance, Tree};
use crate::engine::spatial::{Aabb, transform_bounds};
use std::sync::Arc;

use crate::engine::lighting::transport::{
    TransportAlphaSurface, TransportScene, TransportTextureAddress, TransportTriangle,
};
use crate::engine::materials::{AlphaMode, MaterialAlpha, RawImage};
use glam::{Mat4, Vec3};

const KERNEL: &str = concat!(
    include_str!("../render/wgpu/lighting/ray_buffers.wgsl"),
    include_str!("../render/wgpu/lighting/body_buffers.wgsl"),
    include_str!("../render/wgpu/posed_visibility_layout.wgsl"),
    include_str!("../lighting/tracing.wgsl"),
    include_str!("../lighting/posed_traversal.wgsl"),
    include_str!("../lighting/tracing_scene.wgsl"),
    include_str!("../lighting/probe_grid.wgsl"),
    include_str!("../lighting/probe_paths.wgsl"),
    r#"
struct Trial {
    ray: Ray,
    local: mat4x4<f32>,
};
@group(0) @binding(5) var<storage,read> trials:array<Trial>;
@group(0) @binding(6) var<storage,read_write> hits:array<Hit>;
@compute @workgroup_size(1)
fn check(@builtin(global_invocation_id) id: vec3<u32>) {
    let trial = trials[id.x];
    let ray = trial.ray;
    let o = trial.local * vec4<f32>(ray.origin,1.0);
    let d = trial.local * vec4<f32>(ray.direction,0.0);
    var hit = trace_mesh(Ray(o.xyz,ray.start,d.xyz,ray.end),0u,0u,false);
    // A patch crossing an opaque triangle edge cannot be declared
    // clear or wholly covered. This also holds with reversed winding.
    let apex = vec3<f32>(0.0,0.0,1.0);
    let ray_axis = vec3<f32>(0.0,0.0,-2.0);
    let spread = vec3<f32>(0.0625);
    let x = vec3<f32>(1.0,0.0,0.0);
    let y = vec3<f32>(0.0,1.0,0.0);
    let across = vec3<f32>(-0.25,-0.25,0.0);
    if classify(apex,ray_axis,spread,across,x,y,true)!=2u ||
       classify(apex,ray_axis,spread,across,y,x,true)!=2u ||
       classify(apex,ray_axis,spread,vec3<f32>(0.0),x,y,true)!=1u ||
       classify(apex,ray_axis,spread,vec3<f32>(0.5,0.0,0.0),x,y,true)!=0u ||
       classify(apex,ray_axis,spread,across-2.0*vec3<f32>(0,0,1),x,y,true)!=0u {
        hit = bad_ray();
    }
    // Exercise both words of the endpoint history. A moving slab beyond
    // the probe corners can still reach the biased receiver. Inside the
    // corner extent the opposite octant must also retest crossing rays.
    let center = vec3<f32>(0.0);
    let step = vec3<f32>(1.0);
    let guard = vec3<f32>(0.001);
    let outside = possible_paths(vec3<f32>(0.8,-1,-1),step,center,step,guard);
    let inside = possible_paths(-step,vec3<f32>(1,1,-0.5005),center,step,guard);
    let across_y = possible_paths(vec3<f32>(-1,0.2,-1),step,center,step,guard);
    if octant_taps(outside,step,center)!=255u || octant_taps(outside,-step,center)!=0u ||
       octant_taps(inside,-step,center)!=255u || octant_taps(inside,step,center)!=0x0fu ||
       octant_taps(across_y,-step,center)!=0xccu || octant_taps(across_y,step,center)!=255u {
        hit = bad_ray();
    }
    let boundary=Ray(apex,0.0001,vec3<f32>(0,0,-1),2.0);
    if !ambiguous_hit(boundary,vec3<f32>(1.0,0.5,0.499999)) ||
       !ambiguous_hit(boundary,vec3<f32>(1.999999,0.3,0.4)) ||
       ambiguous_hit(boundary,vec3<f32>(1.0,0.3,0.4)) {
        hit = bad_ray();
    }
    let a = probe_plane(1.0, vec3<f32>(1,0,0), vec3<f32>(-1,0,0));
    let b = probe_plane(1.0, vec3<f32>(0,1,0), vec3<f32>(0,-1,0));
    let nx = vec4<f32>(a.x,b.x,b.x,a.x);
    let ny = vec4<f32>(a.y,b.y,b.y,a.y);
    let nz = vec4<f32>(0.0);
    hit.params.y = plane_visibility(nx,ny,nz,vec3<f32>(0.999,0.999,0.0));
    hit.params.z = plane_visibility(vec4<f32>(a.x),nz,nz,vec3<f32>(1.5,0.7,0.0));
    // A minority wall sample must still request a real segment test.
    // A shallow unanimous hit beside a jamb also needs its finite extent.
    let lone = vec4<f32>(1.0,0.0,0.0,0.0);
    let beyond_wall = vec3<f32>(1.04,0.70,0.0);
    if plane_visibility(nx,ny,nz,beyond_wall) != PROBE_UNCERTAIN ||
       plane_visibility(lone,1.0-lone,nz,beyond_wall) != PROBE_UNCERTAIN ||
       plane_visibility(vec4<f32>(a.x),nz,nz,beyond_wall) != PROBE_UNCERTAIN {
        hit = bad_ray();
    }
    // Retain unrelated secondary light when a bright source is added.
    // Removing the only direct source must not feed its old bounce back.
    let current = vec4<f32>(0.125,-0.025,0.0,0.0);
    if any(switched_bands(0.1251,vec4<f32>(0.0),current)!=current)
        || any(switched_bands(1.0,vec4<f32>(0.0),current)!=vec4<f32>(0.0)) {
        hit = bad_ray();
    }
    // A new cell seeds progressively. A switch and the old and new
    // geometry regions require a complete angular refresh.
    if complete_probe(10) || complete_probe(4) || !complete_probe(2) ||
       !complete_probe(12) || !complete_probe(15) {
        hit = bad_ray();
    }
    // A power change during seeding must not strand low resolution
    // visibility until the next refinement of this cell.
    if !publish_all_planes(false,true,4.0) || publish_all_planes(false,true,5.0) ||
       publish_all_planes(false,false,1.0) || !publish_all_planes(true,false,8.0) {
        hit = bad_ray();
    }
    var response = vec3<f32>(0.0);
    for (var step=0u;step<64u;step++) {
        response = 0.86*(vec3<f32>(0.5)+later_bounce(response));
    }
    hit.params.w = response.r;
    // The same transformed mesh is also reached through the scene entry
    // point. Two overlaid poses exercise alpha, skipped self and true tint.
    let axis = Ray(vec3<f32>(1.5,0.1,1.0), 0.0001, vec3<f32>(0,0,-1), 2.0);
    let hole = Ray(vec3<f32>(0.5,0.1,1.0), 0.0001, vec3<f32>(0,0,-1), 2.0);
    let counts = vec3<u32>(0u,2u,2u);
    let front = trace_scene(axis,counts,0u);
    let ignored = trace_scene(axis,counts,1u);
    let rear = trace_scene(hole,counts,0u);
    if front.key.z != RAY_POSE || front.key.x != 0u || ignored.key.x != 1u ||
        ignored.key.z != RAY_POSE || rear.key.z != RAY_POSE || rear.key.x != 1u {
        hit = bad_ray();
    } else {
        let paint = incident_surface(front).albedo;
        if any(abs(paint - vec3<f32>(0.15,0.85,0.35)) > vec3<f32>(0.002)) { hit = bad_ray(); }
    }
    // A distant covered face blocks the sky even outside both GI grids.
    let high = Ray(vec3<f32>(1.5,0.1,40.0),0.0001,axis.direction,probe_reach(14.0,vec3<f32>(0.8)));
    let distant = trace_scene(high, vec3<u32>(0u), 0u);
    if distant.key.x==RAY_MISS || distant.key.x==RAY_INVALID ||
       abs(distant.params.x-40.0)>0.0001 || probe_reach(14.0,vec3<f32>(0.0))!=14.0 {
        hit = bad_ray();
    }
    let through = trace_scene(hole, counts, 2u);
    if through.key.z != 0u || abs(through.params.x - 1.002) > 0.00005 { hit = bad_ray(); }
    // A masked rigid card moved across two instances of another mesh.
    // Its transformed face normal and the ray parameter remain world-space.
    let solid = Ray(vec3<f32>(11,0.05,-3),0.0001,vec3<f32>(-1,0,0),2.5);
    let open = Ray(vec3<f32>(11,0.05,-1),0.0001,vec3<f32>(-1,0,0),2.5);
    let population = vec3<u32>(5u,2u,2u);
    let moved = trace_scene(solid,population,0u);
    let behind = trace_scene(open,population,0u);
    if moved.key.z == 0u || moved.key.z > 5u || behind.key.z == 0u || behind.key.z > 5u ||
        abs(moved.params.x - 1.0) > 0.0001 || abs(behind.params.x - 1.2) > 0.0001 ||
        behind.key.y == moved.key.y {
        hit = bad_ray();
    } else if incident_surface(moved).geometric.x < 0.999 ||
        any(abs(incident_surface(moved).albedo - vec3<f32>(0.025,0.20,0.80)) > vec3<f32>(0.002)) ||
        any(abs(incident_surface(behind).albedo - vec3<f32>(0.10,0.40,0.80)) > vec3<f32>(0.002)) {
        hit = bad_ray();
    }
    // Only the receiver's own covered texels affect ambient self-occlusion.
    if posed_character_visible(axis.origin,axis.direction,axis.origin+axis.direction,1.0,1.0) ||
       !posed_character_visible(hole.origin,hole.direction,hole.origin+hole.direction,1.0,1.0) ||
       posed_character_visible(hole.origin,hole.direction,hole.origin+hole.direction,2.0,1.0) {
        hit = bad_ray();
    }
    let near = vec3<f32>(0.0,0.0,0.0305);
    let normal = vec3<f32>(0.0,0.0,1.0);
    let grazing = vec3<f32>(1.2,0.0,0.004);
    let biased = receiver_to_probe(grazing);
    if receiver_to_probe(near).z <= 0.0 || receiver_to_probe(-near).z >= 0.0 ||
       dot(biased,normal)<=0.0 || length(biased)>=length(grazing) ||
       length(cross(grazing,biased))>1.0e-6 {
        hit = bad_ray();
    }
    hits[id.x] = hit;
}
"#
);

fn cutout() -> TransportAlphaSurface {
    let sheet = Arc::new(RawImage::new(2, 1, vec![23, 25, 44, 0, 210, 0, 0, 255]));
    TransportAlphaSurface {
        alpha: MaterialAlpha {
            mode: AlphaMode::Cutout,
            opacity: 1.0,
            cutoff: 0.5,
        },
        image: Some(sheet),
        uv: [[0.0, 0.5], [1.0, 0.5], [0.0, 0.5]],
        vertex_alpha: [1.0; 3],
        address: TransportTextureAddress::Clamp,
    }
}

struct Actors {
    roots: [Node; 2],
    faces: [Triangle; 2],
    materials: Vec<[u32; 4]>,
}

/// One full-size cutout card and a second actor immediately behind it.
/// Traversal must still consider the rear actor when the first is excluded.
fn actors() -> Result<Actors, String> {
    use crate::engine::lighting::transport::tracing::PoseMaterials;
    let points = [
        Vec3::ZERO,
        Vec3::new(2.0, 0.0, 0.0),
        Vec3::new(0.0, 2.0, 0.0),
    ];
    let mut topology = Topology::new(&points, std::iter::once(Ok(&[[0, 1, 2]][..])))?;
    let mut table = PoseMaterials::new(512)?;
    topology.paint(|_, _| table.surface([0.15, 0.85, 0.35], Some(&cutout())))?;
    topology.refit(&points.map(|v| v.with_z(0.8)))?;
    let mut sibling = topology.instance(&points)?;
    sibling.paint(|_, _| table.surface([0.0; 3], None))?;
    sibling.refit(&points.map(|v| v.with_z(0.35)))?;
    let first = *topology.triangles.first().ok_or("missing front")?;
    let root = *topology.nodes.first().ok_or("missing front root")?;
    let rear = *sibling.triangles.first().ok_or("missing rear")?;
    let mut other = *sibling.nodes.first().ok_or("missing rear root")?;
    other.first = 1;
    other.escape = 2;
    Ok(Actors {
        roots: [root, other],
        faces: [first, rear],
        materials: table.finish(),
    })
}

fn pane(z: f32) -> Result<TransportTriangle, String> {
    TransportTriangle::new([0.0, 0.0, z], [2.0, 0.0, z], [0.0, 2.0, z], [0.1, 0.4, 0.8])
        .ok_or_else(|| "invalid test triangle".to_string())
}

fn layered_scene() -> Result<TransportScene, String> {
    let mut faces = vec![
        pane(0.0)?,
        pane(-0.002)?,
        pane(0.25)?.with_transmissive(true),
    ];
    for index in 1_u8..36 {
        faces.push(pane(-f32::from(index))?);
    }
    let mut masks = vec![None; faces.len()];
    let input = cutout();
    let Some(first) = masks.first_mut() else {
        return Err("missing test face".into());
    };
    *first = Some(input);
    TransportScene::new(faces)
        .and_then(|scene| scene.with_surface_alpha(masks))
        .ok_or_else(|| "invalid ray scene".to_string())
}

struct Rigid {
    tree: Tree,
    rows: Vec<[u32; 4]>,
}

fn card(mesh: &Arc<TransportScene>, x: f32) -> Instance<'_> {
    let transform = Mat4::from_scale_rotation_translation(
        Vec3::new(2.0, 0.5, 0.75),
        glam::Quat::from_rotation_y(std::f32::consts::FRAC_PI_2),
        Vec3::new(x, 0.0, 0.0),
    );
    let area = Aabb {
        min: [0.0; 3],
        max: [2.0, 2.0, 0.0],
    };
    Instance {
        mesh,
        local: transform.inverse(),
        tint: [1.0; 3],
        bounds: transform_bounds(&area, &transform),
    }
}

fn moving_cards() -> Result<Rigid, String> {
    let plain = Arc::new(TransportScene::new(vec![pane(0.0)?]).ok_or("invalid pane")?);
    let masked = Arc::new(
        TransportScene::new(vec![pane(0.0)?])
            .and_then(|scene| scene.with_surface_alpha(vec![Some(cutout())]))
            .ok_or("invalid mask")?,
    );
    let mut tree = Tree::default();
    let set = |x, tint| {
        [
            (x, &masked, tint),
            (9.2, &plain, [1.0; 3]),
            (9.8, &plain, [1.0; 3]),
        ]
        .into_iter()
        .map(|(at, mesh, pigment)| Instance {
            tint: pigment,
            ..card(mesh, at)
        })
    };
    let rows = tree
        .update(set(6.0, [1.0; 3]), 4096)?
        .ok_or("no rigid mesh")?;
    let unique = plain
        .trace_mesh(4096)?
        .rows
        .len()
        .saturating_add(masked.trace_mesh(4096)?.rows.len());
    assert_eq!(rows.len(), unique);
    assert_eq!(tree.branches.len(), 5);
    // Failing to replace the membership must leave the old tree available.
    assert!(
        tree.update(std::iter::once(0.0).map(|x| card(&plain, x)), 15)
            .is_err()
    );
    assert!(tree.update(set(10.0, [0.25, 0.5, 1.0]), 4096)?.is_none());
    Ok(Rigid { tree, rows })
}

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct Trial {
    origin: [f32; 4],
    direction: [f32; 4],
    local: [[f32; 4]; 4],
}

#[test]
fn ray_queries_match_masked_transformed_grazing_and_thin_surfaces() -> Result<(), String> {
    use wgpu::naga::valid::{Capabilities, ValidationFlags, Validator};
    for source in [KERNEL, super::posed_ambient::SOURCE] {
        let module =
            wgpu::naga::front::wgsl::parse_str(source).map_err(|e| e.emit_to_string(source))?;
        let _info = Validator::new(ValidationFlags::all(), Capabilities::default())
            .validate(&module)
            .map_err(|e| e.emit_to_string(source))?;
    }
    let scene = layered_scene()?;
    let mesh = scene.trace_mesh(16384)?;
    let bytes =
        u64::try_from(std::mem::size_of_val(mesh.rows.as_slice())).map_err(|e| e.to_string())?;
    assert!(
        scene.trace_mesh(bytes.saturating_sub(1)).is_err(),
        "reject incomplete upload"
    );
    let placed = Mat4::from_scale_rotation_translation(
        Vec3::new(0.4, 2.0, 3.0),
        glam::Quat::from_rotation_y(0.35),
        Vec3::new(-1.0, 1.5, 3.0),
    );
    let mut trials = Vec::new();
    let mut answers = Vec::new();
    for (origin, direction, model, expected) in [
        ([1.5, 0.1, 1.0], Vec3::NEG_Z, Mat4::IDENTITY, Some(0)),
        ([0.5, 0.1, 1.0], Vec3::NEG_Z, Mat4::IDENTITY, Some(1)),
        ([2.1, 0.1, 1.0], Vec3::NEG_Z, Mat4::IDENTITY, None),
        ([0.5, 0.1, 1.0], Vec3::NEG_Z, placed, Some(1)),
        ([1.5, 0.1, 1.0], Vec3::NEG_Z, placed, Some(0)),
        ([0.5, 0.1, -0.001], Vec3::NEG_Z, Mat4::IDENTITY, Some(1)),
        ([0.5, 0.1, -0.001], Vec3::X, Mat4::IDENTITY, None),
        (
            [0.25, 0.1, 0.0001],
            Vec3::new(1.0, 0.0, -0.00008),
            Mat4::IDENTITY,
            Some(0),
        ),
        ([0.5, 0.1, -34.75], Vec3::Z, Mat4::IDENTITY, Some(36)),
    ] {
        let world = model.transform_point3(Vec3::from_array(origin));
        let unit = model.transform_vector3(direction).normalize();
        let inverse = model.inverse();
        let local = inverse.transform_point3(world);
        let d = inverse.transform_vector3(unit);
        let hit = scene.intersect(local.to_array(), d.to_array());
        assert_eq!(hit.map(|(_, index)| index), expected, "origin {origin:?}");
        trials.push(Trial {
            origin: world.extend(0.00001).to_array(),
            direction: unit.extend(100.0).to_array(),
            local: inverse.to_cols_array_2d(),
        });
        answers.push(hit);
    }
    let rigid = moving_cards()?;
    if std::env::var("PLACES_NATIVE_RAY_AUDIT").as_deref() == Ok("1") {
        audit(&mesh.rows, &trials, &answers, &rigid)?;
    }
    Ok(())
}

fn audit(
    rows: &[[u32; 4]],
    trials: &[Trial],
    expected: &[Option<(f32, usize)>],
    rigid: &Rigid,
) -> Result<(), String> {
    use wgpu::util::DeviceExt;
    let instance = super::surface::create_instance()?;
    let adapter = pollster::block_on(super::surface::request_adapter(
        &instance,
        super::surface::NATIVE_BACKEND,
        None,
    ))?;
    let (device, queue) =
        pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default()))
            .map_err(|error| error.to_string())?;
    let upload = |contents: &[u8]| {
        device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: None,
            contents,
            usage: wgpu::BufferUsages::STORAGE,
        })
    };
    let scene = upload(bytemuck::cast_slice(rows));
    let bodies = upload(bytemuck::cast_slice(&rigid.tree.branches));
    let geometry = upload(bytemuck::cast_slice(&rigid.rows));
    let cases = upload(bytemuck::cast_slice(trials));
    let count = u32::try_from(trials.len()).map_err(|e| e.to_string())?;
    let buffer = |usage| {
        device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: u64::from(count).saturating_mul(32),
            usage,
            mapped_at_creation: false,
        })
    };
    let output = buffer(wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC);
    let staging = buffer(wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST);
    let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: None,
        source: wgpu::ShaderSource::Wgsl(KERNEL.into()),
    });
    let pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
        label: None,
        layout: None,
        module: &module,
        entry_point: Some("check"),
        compilation_options: wgpu::PipelineCompilationOptions::default(),
        cache: None,
    });
    let posed = actors()?;
    let roots = upload(bytemuck::cast_slice(&posed.roots));
    let faces = upload(bytemuck::cast_slice(&posed.faces));
    let materials = upload(bytemuck::cast_slice(&posed.materials));
    let entries = [0_u32, 1, 2, 3, 4, 5, 6, 12].map(|binding| {
        let source = match binding {
            1 => &geometry,
            2 => &bodies,
            3 => &roots,
            4 => &faces,
            5 => &cases,
            6 => &output,
            12 => &materials,
            _ => &scene,
        };
        wgpu::BindGroupEntry {
            binding,
            resource: source.as_entire_binding(),
        }
    });
    let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: None,
        layout: &pipeline.get_bind_group_layout(0),
        entries: &entries,
    });
    let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
    {
        let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor::default());
        pass.set_pipeline(&pipeline);
        pass.set_bind_group(0, &group, &[]);
        pass.dispatch_workgroups(count, 1, 1);
    }
    encoder.copy_buffer_to_buffer(&output, 0, &staging, 0, output.size());
    let submission = queue
        .submit([encoder.finish()])
        .ok_or("audit submission failed")?;
    readback(&device, &staging, submission)?;
    check_hits(&staging, expected)?;
    crate::engine::logging::info(format_args!(
        "Ray audit passed {count} cases on {:?}",
        adapter.get_info().name
    ));
    staging.unmap();
    exercise_device_errors(&device)
}

// Use only the audit's private native device, after the last readback. An
// invalid staging request must not poison the following valid allocation.
// A closed device must be rejected before the next upload starts.
fn exercise_device_errors(device: &wgpu::Device) -> Result<(), String> {
    use super::renderer::{WgpuRenderer, check_native_device, checked_allocations};
    let loss = WgpuRenderer::watch_device_loss(device);
    let allocate = |usage| {
        checked_allocations(device, &loss, || {
            Ok(device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("audit-error-scope"),
                size: 16,
                usage,
                mapped_at_creation: false,
            }))
        })
    };
    assert!(allocate(wgpu::BufferUsages::empty()).is_err());
    drop(allocate(wgpu::BufferUsages::COPY_DST)?);
    device.destroy();
    let _status = device.poll(wgpu::PollType::Poll);
    assert!(check_native_device(device, &loss).is_err());
    crate::engine::logging::info(
        "Native resource audit passed validation recovery and device closure",
    );
    Ok(())
}

fn readback(
    device: &wgpu::Device,
    staging: &wgpu::Buffer,
    submission: wgpu::SubmissionIndex,
) -> Result<(), String> {
    let (sender, receiver) = std::sync::mpsc::channel();
    staging
        .slice(..)
        .map_async(wgpu::MapMode::Read, move |result| {
            let _delivery = sender.send(result);
        });
    let _status = device
        .poll(wgpu::PollType::Wait {
            submission_index: Some(submission),
            timeout: Some(std::time::Duration::from_secs(10)),
        })
        .map_err(|e| e.to_string())?;
    receiver
        .recv_timeout(std::time::Duration::from_secs(1))
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())?;
    Ok(())
}

fn check_hits(staging: &wgpu::Buffer, expected: &[Option<(f32, usize)>]) -> Result<(), String> {
    let view = staging
        .slice(..)
        .get_mapped_range()
        .map_err(|e| e.to_string())?;
    let hits = bytemuck::try_cast_slice::<u8, [u32; 8]>(&view).map_err(|e| e.to_string())?;
    assert_eq!(hits.len(), expected.len(), "incomplete trace");
    for (index, (hit, reference)) in hits.iter().zip(expected).enumerate() {
        assert_eq!(hit[1], 1.0_f32.to_bits(), "convex corner is visible");
        assert_eq!(hit[2], 0.0_f32.to_bits(), "opaque wall separates sample");
        let steady = 0.43 / (-0.86_f32).mul_add(0.90, 1.0);
        assert!(
            (f32::from_bits(hit[3]) - steady).abs() < 0.00001,
            "bounded repeated diffuse response"
        );
        if let Some((distance, surface)) = reference {
            assert_eq!(usize::try_from(hit[7]).ok(), Some(*surface), "ray {index}");
            assert!(
                (f32::from_bits(hit[0]) - distance).abs() < 0.0001,
                "distance {index}"
            );
        } else {
            assert_eq!(hit[4], u32::MAX - 1, "miss {index}");
        }
    }
    drop(view);
    Ok(())
}
