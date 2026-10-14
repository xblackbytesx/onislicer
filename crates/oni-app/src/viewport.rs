// SPDX-License-Identifier: AGPL-3.0-or-later
//! wgpu 3D viewport with a depth buffer, rendered to an offscreen texture and shown as an egui
//! image. Renders the plate grid + any number of flat-shaded meshes (per-vertex colour, so the
//! selected object can be highlighted). World Z is up.

use oni_geo::{Mat4, Vec2, Vec3};
use wgpu::util::DeviceExt;

const DEPTH_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Depth32Float;

const SHADER: &str = r#"
struct Uniforms {
    view_proj: mat4x4<f32>,
    light_dir: vec4<f32>,
    // x = clip z-min, y = clip z-max (world space); fragments outside [min, max] are discarded.
    clip: vec4<f32>,
    // Per-frame model transform: identity in normal use; the print simulator's upside-down + rising
    // flip. Applied before view_proj. NOTE: `world_z` (clip key) stays pre-model, so the layer clip
    // band remains in slicer space.
    model: mat4x4<f32>,
    // Per-draw object transform, applied first and *included* in the clip key: identity for the
    // static scene, the live drag delta for the object being dragged (see `Scene::moving_model`).
    object: mat4x4<f32>,
};
@group(0) @binding(0) var<uniform> u: Uniforms;

struct VOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) normal: vec3<f32>,
    @location(1) color: vec3<f32>,
    @location(2) world_z: f32,
};

@vertex
fn vs_model(@location(0) pos: vec3<f32>, @location(1) normal: vec3<f32>, @location(2) color: vec3<f32>) -> VOut {
    var o: VOut;
    let wp = u.object * vec4<f32>(pos, 1.0);
    o.clip = u.view_proj * u.model * wp;
    o.normal = (u.object * vec4<f32>(normal, 0.0)).xyz;
    o.color = color;
    o.world_z = wp.z;
    return o;
}

@fragment
fn fs_model(in: VOut) -> @location(0) vec4<f32> {
    // Layer-range clipping: strip geometry above/below the visible band so we can see inside.
    if (in.world_z < u.clip.x || in.world_z > u.clip.y) {
        discard;
    }
    let n = normalize(in.normal);
    let l = normalize(u.light_dir.xyz);
    let d = abs(dot(n, l)) * 0.8 + 0.2;
    return vec4<f32>(in.color * d, 1.0);
}

// Attention-point sphere shader: **bright + nearly flat** (high ambient floor 0.7, only a touch of
// shading for 3D form) and **no layer-range clip discard**, so a marker pops against the model's own
// shaded surface instead of dissolving into it. Paired with a depth-tested, back-face-culled pipeline
// so each convex ball reads as a solid nub half-embedded in the surface (near hemisphere only,
// occluded by the model where it dips below).
@fragment
fn fs_overlay_tri(in: VOut) -> @location(0) vec4<f32> {
    let n = normalize(in.normal);
    let l = normalize(u.light_dir.xyz);
    let d = abs(dot(n, l)) * 0.3 + 0.7;
    return vec4<f32>(in.color * d, 1.0);
}

struct LineOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) color: vec3<f32>,
};

@vertex
fn vs_line(@location(0) pos: vec3<f32>, @location(1) color: vec3<f32>) -> LineOut {
    var o: LineOut;
    o.clip = u.view_proj * u.model * u.object * vec4<f32>(pos, 1.0);
    o.color = color;
    return o;
}

@fragment
fn fs_line(in: LineOut) -> @location(0) vec4<f32> {
    return vec4<f32>(in.color, 1.0);
}

// Clip-plane cap: a flat quad at the cut height, textured with the rasterized slice. Lit texels are
// drawn as a solid cross-section; empty texels are discarded so hollows/holes show through.
@group(1) @binding(0) var cap_tex: texture_2d<f32>;
@group(1) @binding(1) var cap_samp: sampler;

struct CapOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vs_cap(@location(0) pos: vec3<f32>, @location(1) uv: vec2<f32>) -> CapOut {
    var o: CapOut;
    o.clip = u.view_proj * u.model * vec4<f32>(pos, 1.0);
    o.uv = uv;
    return o;
}

@fragment
fn fs_cap(in: CapOut) -> @location(0) vec4<f32> {
    let s = textureSample(cap_tex, cap_samp, in.uv).r;
    if (s < 0.5) {
        discard;
    }
    // Flat, opaque cross-section fill (neutral resin grey), lit as if from straight above.
    return vec4<f32>(0.72, 0.70, 0.66, 1.0);
}
"#;

const GRID_COLOR: [f32; 3] = [0.30, 0.33, 0.40];

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
pub struct Vertex {
    pub pos: [f32; 3],
    pub normal: [f32; 3],
    pub color: [f32; 3],
}

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
pub struct LineVertex {
    pub pos: [f32; 3],
    pub color: [f32; 3],
}

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
pub struct Uniforms {
    view_proj: [[f32; 4]; 4],
    light_dir: [f32; 4],
    clip: [f32; 4],
    model: [[f32; 4]; 4],
    object: [[f32; 4]; 4],
}

impl Uniforms {
    /// The same frame uniforms with a per-draw object transform (the live drag delta).
    pub fn with_object(mut self, object: Mat4) -> Self {
        self.object = object.to_cols_array_2d();
        self
    }
}

/// Vertical field of view (perspective) and, equivalently, the angle whose half-tangent sets the
/// orthographic frustum height — so toggling projection keeps the on-screen scale at the target plane.
/// NOTE: the pan math in `main.rs` hard-codes the half-angle (22.5°); keep the two in sync.
const FOV: f32 = std::f32::consts::FRAC_PI_4; // 45°

/// How the 3D scene is projected.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Projection {
    #[default]
    Perspective,
    Orthographic,
}

/// Orbit camera (yaw/pitch around a target, with a zoom distance). World Z is up.
#[derive(Clone, Copy)]
pub struct Camera {
    pub yaw: f32,
    pub pitch: f32,
    pub distance: f32,
    pub target: Vec3,
    pub projection: Projection,
}

impl Default for Camera {
    fn default() -> Self {
        Self {
            yaw: 0.9,
            pitch: 0.6,
            distance: 250.0,
            target: Vec3::new(100.0, 60.0, 20.0),
            projection: Projection::Perspective,
        }
    }
}

impl Camera {
    pub fn frame(&mut self, build: (f32, f32, f32), zext: (f32, f32)) {
        self.target = Vec3::new(build.0 * 0.5, build.1 * 0.5, (zext.0 + zext.1) * 0.5);
        let span = build
            .0
            .max(build.1)
            .max(build.2)
            .max(zext.1 - zext.0)
            .max(1.0);
        self.distance = span * 1.8;
    }

    fn eye_dir(&self) -> Vec3 {
        Vec3::new(
            self.pitch.cos() * self.yaw.cos(),
            self.pitch.cos() * self.yaw.sin(),
            self.pitch.sin(),
        )
    }

    // glam 0.34 removed the `*_rh` constructors in favour of convention-named modules. wgpu wants
    // NDC depth in [0, 1] with Y up, which is the `directx` module (the `vulkan` one flips Y, the
    // `opengl` one maps depth to [-1, 1]). That is exactly what the old `perspective_rh` /
    // `orthographic_rh` produced; `view_proj_matches_the_pre_glam_034_formulas` pins it, since a
    // wrong pick renders a plausible but subtly wrong viewport that nothing else would catch.
    fn view_proj(&self, aspect: f32) -> Mat4 {
        use glam::camera::rh::{proj::directx, view::look_at_mat4};
        let eye = self.target + self.eye_dir() * self.distance;
        let view = look_at_mat4(eye, self.target, Vec3::Z);
        let far = self.distance * 4.0 + 2000.0;
        let proj = match self.projection {
            Projection::Perspective => directx::perspective(FOV, aspect, 0.5, far),
            Projection::Orthographic => {
                // Half-height = distance·tan(½·FOV): the perspective view's apparent size at the
                // target plane, so the model doesn't jump in size when toggling, and `distance`
                // (zoom) and the pan math keep working unchanged.
                let half_h = self.distance * (FOV * 0.5).tan();
                let half_w = half_h * aspect;
                directx::orthographic(-half_w, half_w, -half_h, half_h, 0.5, far)
            }
        };
        proj * view
    }

    /// Build the per-frame uniforms. `clip_z` is the visible world-Z band `(min, max)` — geometry
    /// outside it is discarded (use a wide band to disable clipping). `model` is an extra transform
    /// applied before the camera (identity for normal rendering; the print simulator's flip/lift).
    pub fn uniforms(&self, aspect: f32, clip_z: (f32, f32), model: Mat4) -> Uniforms {
        let dir = self.eye_dir();
        Uniforms {
            view_proj: self.view_proj(aspect).to_cols_array_2d(),
            light_dir: [dir.x, dir.y, dir.z, 0.0],
            clip: [clip_z.0, clip_z.1, 0.0, 0.0],
            model: model.to_cols_array_2d(),
            object: Mat4::IDENTITY.to_cols_array_2d(),
        }
    }

    /// World-space ray `(origin, direction)` through a normalized-device-coordinate point
    /// (`ndc` components in `[-1, 1]`, y up).
    pub fn ray(&self, aspect: f32, ndc: Vec2) -> (Vec3, Vec3) {
        let inv = self.view_proj(aspect).inverse();
        let near = inv.project_point3(Vec3::new(ndc.x, ndc.y, 0.0));
        let far = inv.project_point3(Vec3::new(ndc.x, ndc.y, 1.0));
        (near, (far - near).normalize_or_zero())
    }

    /// World-space `(right, up)` camera basis vectors, for screen-space panning.
    pub fn basis(&self) -> (Vec3, Vec3) {
        let forward = -self.eye_dir();
        let right = forward.cross(Vec3::Z).normalize_or_zero();
        let up = right.cross(forward).normalize_or_zero();
        (right, up)
    }
}

/// Renderable geometry: all object triangles (with colour) + the plate grid.
#[derive(Default)]
pub struct Scene {
    pub model: Vec<Vertex>,
    pub grid: Vec<LineVertex>,
    /// Overlay lines drawn **last with depth-testing disabled**, so they show *through* opaque
    /// geometry — for markers that sit inside a model (e.g. resin-trap boxes in a hollow cavity)
    /// and would otherwise be hidden behind its surface.
    pub overlay: Vec<LineVertex>,
    /// Marker **triangles** — the attention-point spheres (islands / unplaceable supports). Drawn
    /// **depth-tested** (occluded by the model, so each ball sits half-embedded in its surface) with
    /// a bright, nearly-flat, clip-less shader (`fs_overlay_tri`) so they pop against the model.
    pub overlay_tris: Vec<Vertex>,
    /// The object being dragged (mesh, supports, markers) and its gizmo, drawn with a per-frame
    /// transform instead of being rebuilt: a drag frame then costs one matrix upload rather than a
    /// walk over every triangle on the plate plus a full vertex-buffer upload. Coordinates are the
    /// object's world placement at the moment the drag started.
    pub moving_model: Vec<Vertex>,
    pub moving_lines: Vec<LineVertex>,
}

/// Wireframe of the build volume's height: 4 vertical corner edges + the top rectangle, rising to
/// `bz` mm. (The floor rectangle is already drawn by [`plate_grid`].) Used to visualize the Z
/// constraint; `color` turns warning-red when a model exceeds the build height.
pub fn build_volume_box(bx: f32, by: f32, bz: f32, color: [f32; 3]) -> Vec<LineVertex> {
    let vtx = |x: f32, y: f32, z: f32| LineVertex {
        pos: [x, y, z],
        color,
    };
    let corners = [(0.0, 0.0), (bx, 0.0), (bx, by), (0.0, by)];
    let mut v = Vec::with_capacity(16);
    // Vertical edges at each plate corner.
    for (x, y) in corners {
        v.push(vtx(x, y, 0.0));
        v.push(vtx(x, y, bz));
    }
    // Top rectangle.
    for i in 0..4 {
        let (x0, y0) = corners[i];
        let (x1, y1) = corners[(i + 1) % 4];
        v.push(vtx(x0, y0, bz));
        v.push(vtx(x1, y1, bz));
    }
    v
}

/// Plate grid line vertices on z = 0 spanning `bx` x `by` millimetres.
pub fn plate_grid(bx: f32, by: f32) -> Vec<LineVertex> {
    let mut v = Vec::new();
    let n = 10u32;
    for i in 0..=n {
        let x = bx * i as f32 / n as f32;
        v.push(LineVertex {
            pos: [x, 0.0, 0.0],
            color: GRID_COLOR,
        });
        v.push(LineVertex {
            pos: [x, by, 0.0],
            color: GRID_COLOR,
        });
    }
    for j in 0..=n {
        let y = by * j as f32 / n as f32;
        v.push(LineVertex {
            pos: [0.0, y, 0.0],
            color: GRID_COLOR,
        });
        v.push(LineVertex {
            pos: [bx, y, 0.0],
            color: GRID_COLOR,
        });
    }
    v
}

pub struct Viewport {
    device: wgpu::Device,
    queue: wgpu::Queue,
    model_pipeline: wgpu::RenderPipeline,
    grid_pipeline: wgpu::RenderPipeline,
    /// Depth-test-disabled line pipeline for the `Scene::overlay` channel (see-through markers).
    overlay_pipeline: wgpu::RenderPipeline,
    /// Depth-tested, back-face-culled **triangle** pipeline for `Scene::overlay_tris` (bright,
    /// half-embedded attention spheres).
    overlay_tri_pipeline: wgpu::RenderPipeline,
    uniform_buf: wgpu::Buffer,
    bind_group: wgpu::BindGroup,
    /// Second uniform set for the moving layer (same layout, its own `object` matrix).
    moving_uniform_buf: wgpu::Buffer,
    moving_bind_group: wgpu::BindGroup,
    moving_model_vbuf: Option<wgpu::Buffer>,
    moving_model_count: u32,
    moving_line_vbuf: Option<wgpu::Buffer>,
    moving_line_count: u32,
    model_vbuf: Option<wgpu::Buffer>,
    model_count: u32,
    grid_vbuf: Option<wgpu::Buffer>,
    grid_count: u32,
    overlay_vbuf: Option<wgpu::Buffer>,
    overlay_count: u32,
    overlay_tri_vbuf: Option<wgpu::Buffer>,
    overlay_tri_count: u32,
    // Clip-plane cap (the solid cross-section at the cut). `cap_tex`/`cap_bind_group` are recreated
    // only when the slice resolution changes; the quad VB is rebuilt whenever the cut moves.
    cap_pipeline: wgpu::RenderPipeline,
    cap_bgl: wgpu::BindGroupLayout,
    cap_sampler: wgpu::Sampler,
    cap_tex: Option<wgpu::Texture>,
    cap_bind_group: Option<wgpu::BindGroup>,
    cap_size: (u32, u32),
    cap_vbuf: Option<wgpu::Buffer>,
    cap_count: u32,
    cap_visible: bool,
    color_view: Option<wgpu::TextureView>,
    depth_view: Option<wgpu::TextureView>,
    tex_id: Option<egui::TextureId>,
    size: (u32, u32),
    format: wgpu::TextureFormat,
}

impl Viewport {
    pub fn new(rs: &egui_wgpu::RenderState) -> Self {
        let device = rs.device.clone();
        let format = rs.target_format;

        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("viewport-shader"),
            source: wgpu::ShaderSource::Wgsl(SHADER.into()),
        });
        let bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("viewport-bgl"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            }],
        });
        let uniform_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("viewport-uniform"),
            size: std::mem::size_of::<Uniforms>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("viewport-bg"),
            layout: &bgl,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: uniform_buf.as_entire_binding(),
            }],
        });
        let moving_uniform_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("viewport-moving-uniform"),
            size: std::mem::size_of::<Uniforms>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let moving_bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("viewport-moving-bg"),
            layout: &bgl,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: moving_uniform_buf.as_entire_binding(),
            }],
        });
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("viewport-pl"),
            bind_group_layouts: &[Some(&bgl)],
            immediate_size: 0,
        });

        let model_vbl = wgpu::VertexBufferLayout {
            array_stride: 36,
            step_mode: wgpu::VertexStepMode::Vertex,
            attributes: &[
                wgpu::VertexAttribute {
                    format: wgpu::VertexFormat::Float32x3,
                    offset: 0,
                    shader_location: 0,
                },
                wgpu::VertexAttribute {
                    format: wgpu::VertexFormat::Float32x3,
                    offset: 12,
                    shader_location: 1,
                },
                wgpu::VertexAttribute {
                    format: wgpu::VertexFormat::Float32x3,
                    offset: 24,
                    shader_location: 2,
                },
            ],
        };
        let line_vbl = wgpu::VertexBufferLayout {
            array_stride: 24,
            step_mode: wgpu::VertexStepMode::Vertex,
            attributes: &[
                wgpu::VertexAttribute {
                    format: wgpu::VertexFormat::Float32x3,
                    offset: 0,
                    shader_location: 0,
                },
                wgpu::VertexAttribute {
                    format: wgpu::VertexFormat::Float32x3,
                    offset: 12,
                    shader_location: 1,
                },
            ],
        };

        let model_pipeline = make_pipeline(
            &device,
            &layout,
            &shader,
            "vs_model",
            "fs_model",
            model_vbl.clone(),
            wgpu::PrimitiveTopology::TriangleList,
            format,
            true,
            false,
        );
        let grid_pipeline = make_pipeline(
            &device,
            &layout,
            &shader,
            "vs_line",
            "fs_line",
            line_vbl.clone(),
            wgpu::PrimitiveTopology::LineList,
            format,
            true,
            false,
        );
        // Same line shader, but depth-test disabled so these lines draw over opaque geometry — for
        // markers inside a model (resin-trap boxes) that would otherwise be hidden by its surface.
        let overlay_pipeline = make_pipeline(
            &device,
            &layout,
            &shader,
            "vs_line",
            "fs_line",
            line_vbl,
            wgpu::PrimitiveTopology::LineList,
            format,
            false,
            false,
        );
        // Attention-point spheres: bright, clip-less marker shader, **depth-tested** (so each ball is
        // occluded by the model and reads as a half-embedded nub) + back-face culled (near hemisphere
        // only, so the buried half never paints over the surface).
        let overlay_tri_pipeline = make_pipeline(
            &device,
            &layout,
            &shader,
            "vs_model",
            "fs_overlay_tri",
            model_vbl,
            wgpu::PrimitiveTopology::TriangleList,
            format,
            true,
            true,
        );

        // Cap pipeline: group 0 reuses the camera uniforms; group 1 is the slice texture + sampler.
        let cap_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("viewport-cap-bgl"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });
        let cap_sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("viewport-cap-sampler"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            address_mode_w: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::MipmapFilterMode::Nearest,
            ..Default::default()
        });
        let cap_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("viewport-cap-pl"),
            bind_group_layouts: &[Some(&bgl), Some(&cap_bgl)],
            immediate_size: 0,
        });
        let cap_vbl = wgpu::VertexBufferLayout {
            array_stride: 20,
            step_mode: wgpu::VertexStepMode::Vertex,
            attributes: &[
                wgpu::VertexAttribute {
                    format: wgpu::VertexFormat::Float32x3,
                    offset: 0,
                    shader_location: 0,
                },
                wgpu::VertexAttribute {
                    format: wgpu::VertexFormat::Float32x2,
                    offset: 12,
                    shader_location: 1,
                },
            ],
        };
        let cap_pipeline = make_pipeline(
            &device,
            &cap_layout,
            &shader,
            "vs_cap",
            "fs_cap",
            cap_vbl,
            wgpu::PrimitiveTopology::TriangleList,
            format,
            true,
            false,
        );

        Self {
            device,
            queue: rs.queue.clone(),
            model_pipeline,
            grid_pipeline,
            overlay_pipeline,
            overlay_tri_pipeline,
            uniform_buf,
            bind_group,
            moving_uniform_buf,
            moving_bind_group,
            moving_model_vbuf: None,
            moving_model_count: 0,
            moving_line_vbuf: None,
            moving_line_count: 0,
            model_vbuf: None,
            model_count: 0,
            grid_vbuf: None,
            grid_count: 0,
            overlay_vbuf: None,
            overlay_count: 0,
            overlay_tri_vbuf: None,
            overlay_tri_count: 0,
            cap_pipeline,
            cap_bgl,
            cap_sampler,
            cap_tex: None,
            cap_bind_group: None,
            cap_size: (0, 0),
            cap_vbuf: None,
            cap_count: 0,
            cap_visible: false,
            color_view: None,
            depth_view: None,
            tex_id: None,
            size: (0, 0),
            format,
        }
    }

    pub fn set_scene(&mut self, scene: &Scene) {
        self.model_count = scene.model.len() as u32;
        self.model_vbuf = (!scene.model.is_empty()).then(|| {
            self.device
                .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: Some("viewport-model-vb"),
                    contents: bytemuck::cast_slice(&scene.model),
                    usage: wgpu::BufferUsages::VERTEX,
                })
        });
        self.grid_count = scene.grid.len() as u32;
        self.grid_vbuf = (!scene.grid.is_empty()).then(|| {
            self.device
                .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: Some("viewport-grid-vb"),
                    contents: bytemuck::cast_slice(&scene.grid),
                    usage: wgpu::BufferUsages::VERTEX,
                })
        });
        self.overlay_count = scene.overlay.len() as u32;
        self.overlay_vbuf = (!scene.overlay.is_empty()).then(|| {
            self.device
                .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: Some("viewport-overlay-vb"),
                    contents: bytemuck::cast_slice(&scene.overlay),
                    usage: wgpu::BufferUsages::VERTEX,
                })
        });
        self.moving_model_count = scene.moving_model.len() as u32;
        self.moving_model_vbuf = (!scene.moving_model.is_empty()).then(|| {
            self.device
                .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: Some("viewport-moving-model-vb"),
                    contents: bytemuck::cast_slice(&scene.moving_model),
                    usage: wgpu::BufferUsages::VERTEX,
                })
        });
        self.moving_line_count = scene.moving_lines.len() as u32;
        self.moving_line_vbuf = (!scene.moving_lines.is_empty()).then(|| {
            self.device
                .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: Some("viewport-moving-line-vb"),
                    contents: bytemuck::cast_slice(&scene.moving_lines),
                    usage: wgpu::BufferUsages::VERTEX,
                })
        });
        self.overlay_tri_count = scene.overlay_tris.len() as u32;
        self.overlay_tri_vbuf = (!scene.overlay_tris.is_empty()).then(|| {
            self.device
                .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: Some("viewport-overlay-tri-vb"),
                    contents: bytemuck::cast_slice(&scene.overlay_tris),
                    usage: wgpu::BufferUsages::VERTEX,
                })
        });
    }

    /// Show the clip-plane cap: a quad over the world `rect` = `[x0, y0, x1, y1]` (mm) at height `z`
    /// (mm), textured with the `w`×`h` single-channel slice raster `pixels` (row-major, row 0 = world
    /// y≈0, value 255 = solid). Lit texels render as a solid cross-section; empty texels are discarded.
    pub fn set_cap(&mut self, w: u32, h: u32, pixels: &[u8], rect: [f32; 4], z: f32) {
        if w == 0 || h == 0 || pixels.len() < (w * h) as usize {
            self.cap_visible = false;
            return;
        }
        // (Re)create the texture + bind group only when the slice resolution changes.
        if self.cap_size != (w, h) || self.cap_tex.is_none() {
            let tex = self.device.create_texture(&wgpu::TextureDescriptor {
                label: Some("viewport-cap-tex"),
                size: wgpu::Extent3d {
                    width: w,
                    height: h,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::R8Unorm,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            });
            let view = tex.create_view(&Default::default());
            self.cap_bind_group = Some(self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("viewport-cap-bg"),
                layout: &self.cap_bgl,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::TextureView(&view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::Sampler(&self.cap_sampler),
                    },
                ],
            }));
            self.cap_tex = Some(tex);
            self.cap_size = (w, h);
        }

        // `write_texture` requires `bytes_per_row` aligned to 256; pad rows when the width isn't.
        let align = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
        let padded_bpr = w.div_ceil(align) * align;
        let staging: std::borrow::Cow<[u8]> = if padded_bpr == w {
            std::borrow::Cow::Borrowed(pixels)
        } else {
            let mut buf = vec![0u8; (padded_bpr * h) as usize];
            for row in 0..h as usize {
                let src = row * w as usize;
                let dst = row * padded_bpr as usize;
                buf[dst..dst + w as usize].copy_from_slice(&pixels[src..src + w as usize]);
            }
            std::borrow::Cow::Owned(buf)
        };
        if let Some(tex) = &self.cap_tex {
            self.queue.write_texture(
                wgpu::TexelCopyTextureInfo {
                    texture: tex,
                    mip_level: 0,
                    origin: wgpu::Origin3d::ZERO,
                    aspect: wgpu::TextureAspect::All,
                },
                &staging,
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(padded_bpr),
                    rows_per_image: Some(h),
                },
                wgpu::Extent3d {
                    width: w,
                    height: h,
                    depth_or_array_layers: 1,
                },
            );
        }

        // Quad over the world rect at the cut height. UV maps straight (no flip): texel row 0 / col 0
        // is world (y0, x0), so uv = (world - min) / size.
        let [x0, y0, x1, y1] = rect;
        #[rustfmt::skip]
        let verts: [f32; 30] = [
            x0, y0, z, 0.0, 0.0,
            x1, y0, z, 1.0, 0.0,
            x1, y1, z, 1.0, 1.0,
            x0, y0, z, 0.0, 0.0,
            x1, y1, z, 1.0, 1.0,
            x0, y1, z, 0.0, 1.0,
        ];
        self.cap_vbuf = Some(
            self.device
                .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: Some("viewport-cap-vb"),
                    contents: bytemuck::cast_slice(&verts),
                    usage: wgpu::BufferUsages::VERTEX,
                }),
        );
        self.cap_count = 6;
        self.cap_visible = true;
    }

    /// Hide the clip-plane cap (no active cut).
    pub fn clear_cap(&mut self) {
        self.cap_visible = false;
    }

    fn ensure_targets(&mut self, renderer: &mut egui_wgpu::Renderer, w: u32, h: u32) {
        if self.size == (w, h) && self.color_view.is_some() {
            return;
        }
        let size = wgpu::Extent3d {
            width: w,
            height: h,
            depth_or_array_layers: 1,
        };
        let color = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("viewport-color"),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: self.format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        let depth = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("viewport-depth"),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: DEPTH_FORMAT,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        });
        let color_view = color.create_view(&Default::default());
        let depth_view = depth.create_view(&Default::default());

        match self.tex_id {
            Some(id) => renderer.update_egui_texture_from_wgpu_texture(
                &self.device,
                &color_view,
                wgpu::FilterMode::Linear,
                id,
            ),
            None => {
                self.tex_id = Some(renderer.register_native_texture(
                    &self.device,
                    &color_view,
                    wgpu::FilterMode::Linear,
                ));
            }
        }
        self.color_view = Some(color_view);
        self.depth_view = Some(depth_view);
        self.size = (w, h);
    }

    /// Render the scene into the offscreen target and return the egui texture id to display.
    pub fn render(
        &mut self,
        renderer: &mut egui_wgpu::Renderer,
        w: u32,
        h: u32,
        uniforms: Uniforms,
        moving: Uniforms,
    ) -> Option<egui::TextureId> {
        if w == 0 || h == 0 {
            return self.tex_id;
        }
        self.ensure_targets(renderer, w, h);
        self.queue
            .write_buffer(&self.uniform_buf, 0, bytemuck::bytes_of(&uniforms));
        if self.moving_model_vbuf.is_some() || self.moving_line_vbuf.is_some() {
            self.queue
                .write_buffer(&self.moving_uniform_buf, 0, bytemuck::bytes_of(&moving));
        }

        let color = self.color_view.as_ref()?;
        let depth = self.depth_view.as_ref()?;
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("viewport-encoder"),
            });
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("viewport-pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: color,
                    resolve_target: None,
                    depth_slice: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color {
                            r: 0.06,
                            g: 0.07,
                            b: 0.09,
                            a: 1.0,
                        }),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: depth,
                    depth_ops: Some(wgpu::Operations {
                        load: wgpu::LoadOp::Clear(1.0),
                        store: wgpu::StoreOp::Store,
                    }),
                    stencil_ops: None,
                }),
                multiview_mask: None,
                timestamp_writes: None,
                occlusion_query_set: None,
            });
            if let Some(vb) = &self.grid_vbuf {
                pass.set_pipeline(&self.grid_pipeline);
                pass.set_bind_group(0, &self.bind_group, &[]);
                pass.set_vertex_buffer(0, vb.slice(..));
                pass.draw(0..self.grid_count, 0..1);
            }
            if let Some(vb) = &self.model_vbuf {
                pass.set_pipeline(&self.model_pipeline);
                pass.set_bind_group(0, &self.bind_group, &[]);
                pass.set_vertex_buffer(0, vb.slice(..));
                pass.draw(0..self.model_count, 0..1);
            }
            if let Some(vb) = &self.moving_line_vbuf {
                pass.set_pipeline(&self.grid_pipeline);
                pass.set_bind_group(0, &self.moving_bind_group, &[]);
                pass.set_vertex_buffer(0, vb.slice(..));
                pass.draw(0..self.moving_line_count, 0..1);
            }
            if let Some(vb) = &self.moving_model_vbuf {
                pass.set_pipeline(&self.model_pipeline);
                pass.set_bind_group(0, &self.moving_bind_group, &[]);
                pass.set_vertex_buffer(0, vb.slice(..));
                pass.draw(0..self.moving_model_count, 0..1);
            }
            if self.cap_visible {
                if let (Some(vb), Some(bg)) = (&self.cap_vbuf, &self.cap_bind_group) {
                    pass.set_pipeline(&self.cap_pipeline);
                    pass.set_bind_group(0, &self.bind_group, &[]);
                    pass.set_bind_group(1, bg, &[]);
                    pass.set_vertex_buffer(0, vb.slice(..));
                    pass.draw(0..self.cap_count, 0..1);
                }
            }
            // Marker spheres (attention points) — depth-tested against the model just drawn, so each
            // is occluded/half-embedded — then the see-through overlay lines (trap boxes) last, so a
            // trap outline stays crisp over everything.
            if let Some(vb) = &self.overlay_tri_vbuf {
                pass.set_pipeline(&self.overlay_tri_pipeline);
                pass.set_bind_group(0, &self.bind_group, &[]);
                pass.set_vertex_buffer(0, vb.slice(..));
                pass.draw(0..self.overlay_tri_count, 0..1);
            }
            if let Some(vb) = &self.overlay_vbuf {
                pass.set_pipeline(&self.overlay_pipeline);
                pass.set_bind_group(0, &self.bind_group, &[]);
                pass.set_vertex_buffer(0, vb.slice(..));
                pass.draw(0..self.overlay_count, 0..1);
            }
        }
        self.queue.submit(std::iter::once(encoder.finish()));
        self.tex_id
    }
}

#[allow(clippy::too_many_arguments)]
fn make_pipeline(
    device: &wgpu::Device,
    layout: &wgpu::PipelineLayout,
    shader: &wgpu::ShaderModule,
    vs_entry: &str,
    fs_entry: &str,
    vbl: wgpu::VertexBufferLayout,
    topology: wgpu::PrimitiveTopology,
    format: wgpu::TextureFormat,
    // `true` = normal opaque depth (test Less, write); `false` = an overlay pass that ignores the
    // depth buffer (test Always, no write), so it draws over everything already rendered.
    depth_test: bool,
    // `true` = cull back faces (CCW front) — for depth-disabled solid convex markers, this keeps
    // only the near hemisphere so a sphere reads correctly without a depth buffer to sort it.
    cull_back: bool,
) -> wgpu::RenderPipeline {
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: None,
        layout: Some(layout),
        vertex: wgpu::VertexState {
            module: shader,
            entry_point: Some(vs_entry),
            compilation_options: Default::default(),
            buffers: &[Some(vbl)],
        },
        primitive: wgpu::PrimitiveState {
            topology,
            strip_index_format: None,
            front_face: wgpu::FrontFace::Ccw,
            cull_mode: cull_back.then_some(wgpu::Face::Back),
            unclipped_depth: false,
            polygon_mode: wgpu::PolygonMode::Fill,
            conservative: false,
        },
        depth_stencil: Some(wgpu::DepthStencilState {
            format: DEPTH_FORMAT,
            depth_write_enabled: Some(depth_test),
            depth_compare: Some(if depth_test {
                wgpu::CompareFunction::Less
            } else {
                wgpu::CompareFunction::Always
            }),
            stencil: wgpu::StencilState::default(),
            bias: wgpu::DepthBiasState::default(),
        }),
        multisample: wgpu::MultisampleState {
            count: 1,
            mask: !0,
            alpha_to_coverage_enabled: false,
        },
        fragment: Some(wgpu::FragmentState {
            module: shader,
            entry_point: Some(fs_entry),
            compilation_options: Default::default(),
            targets: &[Some(wgpu::ColorTargetState {
                format,
                blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                write_mask: wgpu::ColorWrites::ALL,
            })],
        }),

        multiview_mask: None,
        cache: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The glam 0.33 `look_at_rh` / `perspective_rh` / `orthographic_rh` maths, reproduced from that
    /// release (MIT/Apache) so the migration to glam 0.34's convention modules is checked against
    /// what the viewport actually rendered before, not against our reading of the new docs.
    fn legacy_view_proj(cam: &Camera, aspect: f32) -> Mat4 {
        use glam::Vec4;
        let eye = cam.target + cam.eye_dir() * cam.distance;
        let f = (cam.target - eye).normalize();
        let s = f.cross(Vec3::Z).normalize();
        let u = s.cross(f);
        let view = Mat4::from_cols(
            Vec4::new(s.x, u.x, -f.x, 0.0),
            Vec4::new(s.y, u.y, -f.y, 0.0),
            Vec4::new(s.z, u.z, -f.z, 0.0),
            Vec4::new(-eye.dot(s), -eye.dot(u), eye.dot(f), 1.0),
        );
        let (near, far) = (0.5, cam.distance * 4.0 + 2000.0);
        let proj = match cam.projection {
            Projection::Perspective => {
                let (sin_fov, cos_fov) = (0.5 * FOV).sin_cos();
                let h = cos_fov / sin_fov;
                let w = h / aspect;
                let r = far / (near - far);
                Mat4::from_cols(
                    Vec4::new(w, 0.0, 0.0, 0.0),
                    Vec4::new(0.0, h, 0.0, 0.0),
                    Vec4::new(0.0, 0.0, r, -1.0),
                    Vec4::new(0.0, 0.0, r * near, 0.0),
                )
            }
            Projection::Orthographic => {
                let half_h = cam.distance * (FOV * 0.5).tan();
                let half_w = half_h * aspect;
                let (rw, rh) = (1.0 / (2.0 * half_w), 1.0 / (2.0 * half_h));
                let r = 1.0 / (near - far);
                Mat4::from_cols(
                    Vec4::new(rw + rw, 0.0, 0.0, 0.0),
                    Vec4::new(0.0, rh + rh, 0.0, 0.0),
                    Vec4::new(0.0, 0.0, r, 0.0),
                    Vec4::new(0.0, 0.0, r * near, 1.0),
                )
            }
        };
        proj * view
    }

    #[test]
    fn view_proj_matches_the_pre_glam_034_formulas() {
        for projection in [Projection::Perspective, Projection::Orthographic] {
            for (yaw, pitch, distance) in [(0.3f32, 0.6f32, 180.0f32), (-2.1, -0.9, 35.0)] {
                let cam = Camera {
                    target: Vec3::new(60.0, 40.0, 25.0),
                    yaw,
                    pitch,
                    distance,
                    projection,
                };
                let (new, old) = (cam.view_proj(1.6), legacy_view_proj(&cam, 1.6));
                for (a, b) in new.to_cols_array().iter().zip(old.to_cols_array()) {
                    assert!(
                        (a - b).abs() <= 1e-5 * b.abs().max(1.0),
                        "{projection:?}: {new:?} vs {old:?}"
                    );
                }
            }
        }
    }
}
