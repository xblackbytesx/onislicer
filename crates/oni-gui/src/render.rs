// SPDX-License-Identifier: AGPL-3.0-or-later
//! The 3D viewport renderer: wgpu into an offscreen target that egui shows as an image.
//!
//! **Geometry is uploaded once and drawn by transform.** Each mesh (and each support structure)
//! gets a vertex buffer in its own frame the first time it is drawn, kept for as long as it keeps
//! being drawn. Moving, rotating or scaling an object, selecting it or recoloring it changes a
//! 100-byte uniform, never a vertex. That is what keeps a drag on a million-triangle model at
//! frame rate without any special "moving layer".
//!
//! **Positions only, indexed.** Each distinct corner is stored once (12 bytes) and triangles
//! index into it; the flat normal is worked out per pixel in the shader from how the position
//! changes across the screen. About a quarter of the memory and vertex traffic of a vertex per
//! corner with a stored normal, and the normal is right under any scale. The shading never
//! depends on which way a normal points (it faces it toward the viewer), so a normal that does
//! not know the mesh's winding loses nothing.
//!
//! **Large geometry is prepared off the UI thread.** Welding the corners of a few million
//! triangles takes long enough to freeze the window, so anything over [`INLINE_TRIANGLES`] is
//! prepared on a thread, which also builds the mesh's ray index for picking. Until it lands, a
//! draw shows what its [`Draw::owner`] showed last (supports before an edit, the cut face before
//! the slider moved), or nothing for something new.

use glam::{Mat4, Vec3};
use oni_geo::support::SupportStructure;
use oni_geo::thickness::Piece;
use oni_geo::Mesh;
use std::collections::HashMap;
use std::sync::mpsc;
use std::sync::Arc;
use std::time::Instant;
use wgpu::util::DeviceExt;

/// Geometry up to this many triangles is prepared inline: a few milliseconds at most.
const INLINE_TRIANGLES: usize = 100_000;

const DEPTH_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Depth32Float;
/// The rim around the selected object in the soft shading: the accent, in linear color, and
/// how strong it is at the silhouette.
const SELECTION_RIM: [f32; 4] = [0.95, 0.55, 0.10, 0.9];

const SHADER: &str = r#"
struct Uniforms {
    view_proj: mat4x4<f32>,
    // Object frame to world.
    object: mat4x4<f32>,
    // Direction toward the eye, world space: the light of the plain shading, and the view
    // direction of the soft one.
    light_dir: vec4<f32>,
    // Soft shading's key light: from the eye, raised and to the left. World space.
    key_dir: vec4<f32>,
    // Soft shading's rim around the selected object: rgb, and strength in w (0 = none).
    rim: vec4<f32>,
    // x = lowest visible world z, y = highest; fragments outside are discarded when params.y > 0.
    clip: vec4<f32>,
    tint: vec4<f32>,
    // x = ambient floor (how flat the shading is), y = 1 to apply the z clip,
    // z = 1 for the soft shading, w = the thickness below which a wall is colored.
    params: vec4<f32>,
};
@group(0) @binding(0) var<uniform> u: Uniforms;

struct MeshOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) world: vec3<f32>,
};

@vertex
fn vs_mesh(@location(0) pos: vec3<f32>) -> MeshOut {
    var o: MeshOut;
    let wp = u.object * vec4<f32>(pos, 1.0);
    o.clip = u.view_proj * wp;
    o.world = wp.xyz;
    return o;
}

struct ThinOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) world: vec3<f32>,
    @location(1) thickness: f32,
};

@vertex
fn vs_thin(@location(0) pos: vec3<f32>, @location(1) thickness: f32) -> ThinOut {
    var o: ThinOut;
    let wp = u.object * vec4<f32>(pos, 1.0);
    o.clip = u.view_proj * wp;
    o.world = wp.xyz;
    o.thickness = thickness;
    return o;
}

@fragment
fn fs_mesh(in: MeshOut) -> @location(0) vec4<f32> {
    return surface(in.world, u.tint.rgb);
}

// Red at nothing, yellow at the limit, and the model's own color from there.
@fragment
fn fs_thin(in: ThinOut) -> @location(0) vec4<f32> {
    let share = in.thickness / max(u.params.w, 0.001);
    let thin = mix(vec3<f32>(0.80, 0.03, 0.05), vec3<f32>(1.0, 0.80, 0.10), clamp(share, 0.0, 1.0));
    return surface(in.world, select(u.tint.rgb, thin, share < 1.0));
}

fn surface(world: vec3<f32>, tint: vec3<f32>) -> vec4<f32> {
    // The face's plane from how the world position changes between neighboring pixels: the flat
    // normal, up to its sign, which the shading below does not use. Taken before the discard, in
    // uniform control flow, as derivatives must be.
    let across = cross(dpdx(world), dpdy(world));
    let l = normalize(u.light_dir.xyz);
    if (u.params.y > 0.5 && (world.z < u.clip.x || world.z > u.clip.y)) {
        discard;
    }
    var n = l;
    if (dot(across, across) > 0.0) {
        n = normalize(across);
    }
    if (u.params.z < 0.5) {
        // Plain: lit from the eye. Two-sided: an inside-out or open mesh is still lit, so its
        // shape stays readable.
        let d = abs(dot(n, l)) * (1.0 - u.params.x) + u.params.x;
        return vec4<f32>(tint * d, 1.0);
    }
    // Soft: the side of the face that looks at the viewer, so open meshes still read.
    var f = n;
    if (dot(n, l) < 0.0) {
        f = -n;
    }
    let key = normalize(u.key_dir.xyz);
    // A key light from above-left of the eye gives faces different brightness at every angle,
    // where light from the eye itself flattens what faces the viewer.
    let diffuse = max(dot(f, key), 0.0);
    // Sky from above, ground from below: undersides darker, the cue that a part is lifted.
    let sky = mix(0.26, 0.48, f.z * 0.5 + 0.5);
    // A small, broad highlight: enough to show curvature, not enough to look like plastic.
    let half_vector = normalize(key + l);
    let spec = pow(max(dot(f, half_vector), 0.0), 36.0) * 0.10;
    var c = tint * (sky + diffuse * 0.62) + vec3<f32>(spec);
    // Faces seen edge-on: a faint light edge on everything, and the rim color around the
    // selected object.
    let edge = pow(1.0 - clamp(dot(f, l), 0.0, 1.0), 3.0);
    c = c + vec3<f32>(edge * 0.05) + u.rim.rgb * (edge * u.rim.w);
    return vec4<f32>(c, 1.0);
}

struct LineOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) color: vec3<f32>,
};

@vertex
fn vs_line(@location(0) pos: vec3<f32>, @location(1) color: vec3<f32>) -> LineOut {
    var o: LineOut;
    o.clip = u.view_proj * u.object * vec4<f32>(pos, 1.0);
    o.color = color;
    return o;
}

@fragment
fn fs_line(in: LineOut) -> @location(0) vec4<f32> {
    return vec4<f32>(in.color, 1.0);
}
"#;

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct Uniforms {
    view_proj: [[f32; 4]; 4],
    object: [[f32; 4]; 4],
    light_dir: [f32; 4],
    key_dir: [f32; 4],
    rim: [f32; 4],
    clip: [f32; 4],
    tint: [f32; 4],
    params: [f32; 4],
}

/// A colored line endpoint, world space.
#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
pub struct LineVertex {
    pub pos: [f32; 3],
    pub color: [f32; 3],
}

/// Something with triangles to draw. Cheap to clone; identity is the allocation it points at.
#[derive(Clone)]
pub enum Geometry {
    Mesh(Arc<Mesh>),
    /// Every solid of a support structure (columns, braces, raft), as one buffer.
    Supports(Arc<SupportStructure>),
    /// A surface that knows how thick the model is under it.
    Thin(Arc<Vec<Piece>>),
}

impl Geometry {
    fn key(&self) -> usize {
        match self {
            Geometry::Mesh(m) => Arc::as_ptr(m) as usize,
            Geometry::Supports(s) => Arc::as_ptr(s) as usize,
            Geometry::Thin(p) => Arc::as_ptr(p) as usize,
        }
    }

    fn triangles(&self) -> usize {
        match self {
            Geometry::Mesh(m) => m.triangles.len(),
            Geometry::Supports(s) => s.solids.iter().map(|m| m.triangles.len()).sum(),
            Geometry::Thin(p) => p.len(),
        }
    }

    /// Each distinct corner once, and the triangles as indices into them. Corners are shared
    /// when their positions are bit-identical, which is how an STL repeats them.
    fn prepare(&self) -> Prepared {
        if let Geometry::Thin(pieces) = self {
            // Neighbors differ in thickness, so they share no corners.
            let corner = |p: &Piece, v: Vec3| [v.x, v.y, v.z, p.thickness_mm.min(1.0e6)];
            let vertices: Vec<[f32; 4]> = pieces
                .iter()
                .flat_map(|p| p.corners.map(|v| corner(p, v)))
                .collect();
            return Prepared {
                indices: (0..vertices.len() as u32).collect(),
                vertices: bytemuck::cast_slice(&vertices).to_vec(),
            };
        }
        let n = self.triangles();
        let mut positions: Vec<[f32; 3]> = Vec::with_capacity(n / 2 + 3);
        let mut indices: Vec<u32> = Vec::with_capacity(n * 3);
        let mut seen: HashMap<[u32; 3], u32> = HashMap::with_capacity(n / 2 + 3);
        let mut push = |mesh: &Mesh| {
            for t in &mesh.triangles {
                for v in t.vertices {
                    let key = [v.x.to_bits(), v.y.to_bits(), v.z.to_bits()];
                    let i = *seen.entry(key).or_insert_with(|| {
                        positions.push(v.to_array());
                        positions.len() as u32 - 1
                    });
                    indices.push(i);
                }
            }
        };
        match self {
            Geometry::Mesh(m) => push(m),
            Geometry::Supports(s) => s.solids.iter().for_each(&mut push),
            Geometry::Thin(_) => {}
        }
        Prepared {
            vertices: bytemuck::cast_slice(&positions).to_vec(),
            indices,
        }
    }
}

/// Geometry ready to upload.
struct Prepared {
    /// As the GPU reads them: a position, with the thickness behind it for [`Geometry::Thin`].
    vertices: Vec<u8>,
    indices: Vec<u32>,
}

/// How a draw is shaded.
#[derive(Clone, Copy, PartialEq)]
pub enum Shading {
    /// Normal lit surface, cut by the layer clip.
    Lit,
    /// Lit, and the selected object: soft shading puts a rim around it.
    Selected,
    /// Bright and nearly flat, never clipped: a marker that has to stand out against the model.
    Marker,
}

/// One thing to draw this frame.
pub struct Draw {
    /// What this draw stands for, stable while its geometry is replaced: a new version that is
    /// still being prepared shows the owner's last one in the meantime. 0 = none.
    pub owner: u64,
    pub geometry: Geometry,
    /// The geometry's frame to the world.
    pub transform: Mat4,
    pub color: [f32; 3],
    pub shading: Shading,
}

/// Everything in one frame.
#[derive(Default)]
pub struct Frame {
    pub draws: Vec<Draw>,
    /// Depth-tested lines: plate grid, build volume, gizmos.
    pub lines: Vec<LineVertex>,
    /// Lines drawn over everything, visible through the model: outlines of things inside it.
    pub overlay_lines: Vec<LineVertex>,
    pub view_proj: Mat4,
    /// Direction toward the eye, which is where the light is.
    pub light_dir: glam::Vec3,
    /// The soft shading's key light, and whether it is on.
    pub key_dir: glam::Vec3,
    pub soft: bool,
    /// Walls thinner than this (mm) are colored, on [`Geometry::Thin`].
    pub thin_mm: f32,
    /// World z band left visible by the layer clip.
    pub clip_z: (f32, f32),
    pub background: [f64; 3],
}

struct GpuMesh {
    vertices: wgpu::Buffer,
    indices: wgpu::Buffer,
    /// Index count.
    count: u32,
    bytes: u64,
    /// Keeps the allocation alive, so its address cannot come to mean other geometry while
    /// this entry exists.
    source: Geometry,
    used: bool,
}

struct Slot {
    buffer: wgpu::Buffer,
    bind_group: wgpu::BindGroup,
}

pub struct Renderer {
    device: wgpu::Device,
    queue: wgpu::Queue,
    bgl: wgpu::BindGroupLayout,
    mesh_pipeline: wgpu::RenderPipeline,
    thin_pipeline: wgpu::RenderPipeline,
    line_pipeline: wgpu::RenderPipeline,
    overlay_pipeline: wgpu::RenderPipeline,
    meshes: HashMap<usize, GpuMesh>,
    /// Geometry being prepared on a thread, by key.
    pending: HashMap<usize, Geometry>,
    done_tx: mpsc::Sender<(usize, Prepared)>,
    done_rx: mpsc::Receiver<(usize, Prepared)>,
    /// What each owner drew last that was ready: its key and transform.
    shown: HashMap<u64, (usize, Mat4)>,
    /// Asks for a frame when prepared geometry is waiting to be uploaded.
    wake: Arc<dyn Fn() + Send + Sync>,
    stats: RenderStats,
    /// One uniform buffer per draw, reused frame to frame; grows to the most draws seen.
    slots: Vec<Slot>,
    color_view: Option<wgpu::TextureView>,
    depth_view: Option<wgpu::TextureView>,
    tex_id: Option<egui::TextureId>,
    size: (u32, u32),
    format: wgpu::TextureFormat,
}

impl Renderer {
    pub fn new(rs: &egui_wgpu::RenderState, wake: impl Fn() + Send + Sync + 'static) -> Self {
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
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("viewport-pl"),
            bind_group_layouts: &[Some(&bgl)],
            immediate_size: 0,
        });
        // Lines: position and color. Meshes: position only.
        let line_attributes = [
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
        ];
        let vbl = || wgpu::VertexBufferLayout {
            array_stride: 24,
            step_mode: wgpu::VertexStepMode::Vertex,
            attributes: &line_attributes,
        };
        let mesh_attributes = [wgpu::VertexAttribute {
            format: wgpu::VertexFormat::Float32x3,
            offset: 0,
            shader_location: 0,
        }];
        let mesh_pipeline = make_pipeline(
            &device,
            &layout,
            &shader,
            ("vs_mesh", "fs_mesh"),
            wgpu::VertexBufferLayout {
                array_stride: 12,
                step_mode: wgpu::VertexStepMode::Vertex,
                attributes: &mesh_attributes,
            },
            wgpu::PrimitiveTopology::TriangleList,
            format,
            true,
        );
        let thin_attributes = [
            wgpu::VertexAttribute {
                format: wgpu::VertexFormat::Float32x3,
                offset: 0,
                shader_location: 0,
            },
            wgpu::VertexAttribute {
                format: wgpu::VertexFormat::Float32,
                offset: 12,
                shader_location: 1,
            },
        ];
        let thin_pipeline = make_pipeline(
            &device,
            &layout,
            &shader,
            ("vs_thin", "fs_thin"),
            wgpu::VertexBufferLayout {
                array_stride: 16,
                step_mode: wgpu::VertexStepMode::Vertex,
                attributes: &thin_attributes,
            },
            wgpu::PrimitiveTopology::TriangleList,
            format,
            true,
        );
        let line_pipeline = make_pipeline(
            &device,
            &layout,
            &shader,
            ("vs_line", "fs_line"),
            vbl(),
            wgpu::PrimitiveTopology::LineList,
            format,
            true,
        );
        let overlay_pipeline = make_pipeline(
            &device,
            &layout,
            &shader,
            ("vs_line", "fs_line"),
            vbl(),
            wgpu::PrimitiveTopology::LineList,
            format,
            false,
        );
        let (done_tx, done_rx) = mpsc::channel();
        Self {
            device,
            queue: rs.queue.clone(),
            bgl,
            mesh_pipeline,
            thin_pipeline,
            line_pipeline,
            overlay_pipeline,
            meshes: HashMap::new(),
            pending: HashMap::new(),
            done_tx,
            done_rx,
            shown: HashMap::new(),
            wake: Arc::new(wake),
            stats: RenderStats::default(),
            slots: Vec::new(),
            color_view: None,
            depth_view: None,
            tex_id: None,
            size: (0, 0),
            format,
        }
    }

    fn slot(&mut self, index: usize) -> &Slot {
        while self.slots.len() <= index {
            let buffer = self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("viewport-uniform"),
                size: std::mem::size_of::<Uniforms>() as u64,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            let bind_group = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("viewport-bg"),
                layout: &self.bgl,
                entries: &[wgpu::BindGroupEntry {
                    binding: 0,
                    resource: buffer.as_entire_binding(),
                }],
            });
            self.slots.push(Slot { buffer, bind_group });
        }
        &self.slots[index]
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

    /// Render `frame` at `w` x `h` pixels and return the texture to show.
    pub fn render(
        &mut self,
        renderer: &mut egui_wgpu::Renderer,
        w: u32,
        h: u32,
        frame: &Frame,
    ) -> Option<egui::TextureId> {
        if w == 0 || h == 0 {
            return self.tex_id;
        }
        self.ensure_targets(renderer, w, h);

        let started = Instant::now();
        // Take in what threads have prepared since the last frame.
        while let Ok((key, prepared)) = self.done_rx.try_recv() {
            if let Some(geometry) = self.pending.remove(&key) {
                self.upload(key, geometry, &prepared);
            }
        }
        // Prepare what is new, note what is in use, drop what was not drawn this frame. `chosen`
        // is what each draw actually shows: its own geometry when ready, else its owner's last.
        for m in self.meshes.values_mut() {
            m.used = false;
        }
        let mut chosen: Vec<Option<(usize, Mat4)>> = Vec::with_capacity(frame.draws.len());
        for d in &frame.draws {
            let key = d.geometry.key();
            if !self.meshes.contains_key(&key) && !self.pending.contains_key(&key) {
                if d.geometry.triangles() <= INLINE_TRIANGLES {
                    let prepared = d.geometry.prepare();
                    self.upload(key, d.geometry.clone(), &prepared);
                } else {
                    self.pending.insert(key, d.geometry.clone());
                    let (geometry, tx, wake) =
                        (d.geometry.clone(), self.done_tx.clone(), self.wake.clone());
                    std::thread::spawn(move || {
                        let prepared = geometry.prepare();
                        // Picking wants the ray index of every model on screen; this thread
                        // is already paying for a pass over it.
                        if let Geometry::Mesh(m) = &geometry {
                            m.build_ray_index();
                        }
                        if tx.send((key, prepared)).is_ok() {
                            wake();
                        }
                        // Then, with the model already on screen, the index that seats it
                        // on the plate in microseconds during a tilt or scale drag (same
                        // answer as the walk it replaces; until it is there, the walk).
                        if let Geometry::Mesh(m) = &geometry {
                            m.build_extent_index();
                        }
                    });
                }
            }
            let pick = if self.meshes.contains_key(&key) {
                if d.owner != 0 {
                    self.shown.insert(d.owner, (key, d.transform));
                }
                Some((key, d.transform))
            } else {
                (d.owner != 0)
                    .then(|| self.shown.get(&d.owner).copied())
                    .flatten()
                    .filter(|(k, _)| self.meshes.contains_key(k))
            };
            if let Some((k, _)) = pick {
                if let Some(m) = self.meshes.get_mut(&k) {
                    m.used = true;
                }
            }
            chosen.push(pick);
        }
        self.meshes.retain(|_, m| m.used);
        let live: std::collections::HashSet<u64> = frame
            .draws
            .iter()
            .map(|d| d.owner)
            .filter(|&o| o != 0)
            .collect();
        self.shown.retain(|owner, _| live.contains(owner));
        self.stats.triangles = chosen
            .iter()
            .flatten()
            .filter_map(|(k, _)| self.meshes.get(k))
            .map(|m| u64::from(m.count / 3))
            .sum();
        self.stats.gpu_bytes = self.meshes.values().map(|m| m.bytes).sum();
        self.stats.preparing = self.pending.len();

        let base = Uniforms {
            view_proj: frame.view_proj.to_cols_array_2d(),
            object: Mat4::IDENTITY.to_cols_array_2d(),
            light_dir: frame.light_dir.extend(0.0).to_array(),
            key_dir: frame.key_dir.extend(0.0).to_array(),
            rim: [0.0; 4],
            clip: [frame.clip_z.0, frame.clip_z.1, 0.0, 0.0],
            tint: [1.0; 4],
            params: [0.0; 4],
        };
        // Slot 0 carries the plain world-space uniforms the lines use; draws follow.
        let queue = self.queue.clone();
        queue.write_buffer(&self.slot(0).buffer, 0, bytemuck::bytes_of(&base));
        for (i, d) in frame.draws.iter().enumerate() {
            let transform = chosen[i].map_or(d.transform, |(_, t)| t);
            let u = Uniforms {
                object: transform.to_cols_array_2d(),
                tint: [d.color[0], d.color[1], d.color[2], 1.0],
                params: match d.shading {
                    Shading::Lit | Shading::Selected => {
                        [0.22, 1.0, if frame.soft { 1.0 } else { 0.0 }, frame.thin_mm]
                    }
                    Shading::Marker => [0.75, 0.0, 0.0, 0.0],
                },
                rim: match d.shading {
                    Shading::Selected => SELECTION_RIM,
                    _ => [0.0; 4],
                },
                ..base
            };
            queue.write_buffer(&self.slot(i + 1).buffer, 0, bytemuck::bytes_of(&u));
        }
        let line_buffer = |lines: &[LineVertex], label| {
            (!lines.is_empty()).then(|| {
                self.device
                    .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                        label: Some(label),
                        contents: bytemuck::cast_slice(lines),
                        usage: wgpu::BufferUsages::VERTEX,
                    })
            })
        };
        let lines = line_buffer(&frame.lines, "viewport-lines");
        let overlay = line_buffer(&frame.overlay_lines, "viewport-overlay");

        let color = self.color_view.as_ref()?;
        let depth = self.depth_view.as_ref()?;
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("viewport-encoder"),
            });
        {
            let [r, g, b] = frame.background;
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("viewport-pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: color,
                    resolve_target: None,
                    depth_slice: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color { r, g, b, a: 1.0 }),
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
            if let Some(vb) = &lines {
                pass.set_pipeline(&self.line_pipeline);
                pass.set_bind_group(0, &self.slots[0].bind_group, &[]);
                pass.set_vertex_buffer(0, vb.slice(..));
                pass.draw(0..frame.lines.len() as u32, 0..1);
            }
            for (i, pick) in chosen.iter().enumerate() {
                let Some(m) = pick.and_then(|(k, _)| self.meshes.get(&k)) else {
                    continue;
                };
                pass.set_pipeline(match m.source {
                    Geometry::Thin(_) => &self.thin_pipeline,
                    _ => &self.mesh_pipeline,
                });
                pass.set_bind_group(0, &self.slots[i + 1].bind_group, &[]);
                pass.set_vertex_buffer(0, m.vertices.slice(..));
                pass.set_index_buffer(m.indices.slice(..), wgpu::IndexFormat::Uint32);
                pass.draw_indexed(0..m.count, 0, 0..1);
            }
            if let Some(vb) = &overlay {
                pass.set_pipeline(&self.overlay_pipeline);
                pass.set_bind_group(0, &self.slots[0].bind_group, &[]);
                pass.set_vertex_buffer(0, vb.slice(..));
                pass.draw(0..frame.overlay_lines.len() as u32, 0..1);
            }
        }
        self.queue.submit(std::iter::once(encoder.finish()));
        self.stats.cpu_ms = started.elapsed().as_secs_f32() * 1000.0;
        self.tex_id
    }

    /// What the last frame drew and what it cost (see [`RenderStats`]).
    pub fn stats(&self) -> RenderStats {
        self.stats
    }

    fn upload(&mut self, key: usize, geometry: Geometry, p: &Prepared) {
        if p.indices.is_empty() {
            return;
        }
        let vertices = self
            .device
            .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("viewport-mesh"),
                contents: &p.vertices,
                usage: wgpu::BufferUsages::VERTEX,
            });
        let indices = self
            .device
            .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("viewport-mesh-indices"),
                contents: bytemuck::cast_slice(&p.indices),
                usage: wgpu::BufferUsages::INDEX,
            });
        self.meshes.insert(
            key,
            GpuMesh {
                vertices,
                indices,
                count: p.indices.len() as u32,
                bytes: (p.vertices.len() + p.indices.len() * 4) as u64,
                source: geometry,
                // Uploaded between frames, it is kept until a frame does not draw it.
                used: true,
            },
        );
    }
}

/// The renderer's side of the frame-time readout.
#[derive(Clone, Copy, Debug, Default)]
pub struct RenderStats {
    /// Triangles drawn in the last frame.
    pub triangles: u64,
    /// GPU memory held by mesh geometry.
    pub gpu_bytes: u64,
    /// Geometry still being prepared on threads.
    pub preparing: usize,
    /// CPU time the last frame spent in the renderer, uploads included (not the GPU's own time).
    pub cpu_ms: f32,
}

#[allow(clippy::too_many_arguments)]
fn make_pipeline(
    device: &wgpu::Device,
    layout: &wgpu::PipelineLayout,
    shader: &wgpu::ShaderModule,
    (vs_entry, fs_entry): (&str, &str),
    vbl: wgpu::VertexBufferLayout,
    topology: wgpu::PrimitiveTopology,
    format: wgpu::TextureFormat,
    // `true` = ordinary opaque depth; `false` = drawn over everything, ignoring depth.
    depth_test: bool,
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
            cull_mode: None,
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
    /// The shader parses and validates as wgpu will see it, so a mistake in it is a failed test
    /// here and not a window that never opens.
    #[test]
    fn the_shader_is_valid_wgsl() {
        let module = naga::front::wgsl::parse_str(super::SHADER)
            .unwrap_or_else(|e| panic!("{}", e.emit_to_string(super::SHADER)));
        naga::valid::Validator::new(
            naga::valid::ValidationFlags::all(),
            naga::valid::Capabilities::empty(),
        )
        .validate(&module)
        .unwrap_or_else(|e| panic!("{}", e.emit_to_string(super::SHADER)));
        for entry in [
            "vs_mesh", "fs_mesh", "vs_thin", "fs_thin", "vs_line", "fs_line",
        ] {
            assert!(
                module.entry_points.iter().any(|p| p.name == entry),
                "{entry}"
            );
        }
        // The uniform block the shader reads is the one the app writes.
        let size = module
            .types
            .iter()
            .find(|(_, t)| t.name.as_deref() == Some("Uniforms"))
            .map(|(_, t)| t.inner.size(module.to_ctx()))
            .unwrap();
        assert_eq!(size as usize, std::mem::size_of::<super::Uniforms>());
    }
}
