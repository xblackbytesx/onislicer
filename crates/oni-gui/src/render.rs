// SPDX-License-Identifier: AGPL-3.0-or-later
//! The 3D viewport renderer: wgpu into an offscreen target that egui shows as an image.
//!
//! **Geometry is uploaded once and drawn by transform.** Each mesh (and each support structure)
//! gets a vertex buffer in its own frame the first time it is drawn, kept for as long as it keeps
//! being drawn. Moving, rotating or scaling an object, selecting it or recolouring it changes a
//! 100-byte uniform, never a vertex. That is what keeps a drag on a million-triangle model at
//! frame rate without any special "moving layer".

use glam::Mat4;
use oni_geo::support::SupportStructure;
use oni_geo::Mesh;
use std::collections::HashMap;
use std::sync::Arc;
use wgpu::util::DeviceExt;

const DEPTH_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Depth32Float;
/// The rim around the selected object in the soft shading: the accent, in linear colour, and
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
    // z = 1 for the soft shading.
    params: vec4<f32>,
};
@group(0) @binding(0) var<uniform> u: Uniforms;

struct MeshOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) normal: vec3<f32>,
    @location(1) world_z: f32,
};

@vertex
fn vs_mesh(@location(0) pos: vec3<f32>, @location(1) normal: vec3<f32>) -> MeshOut {
    var o: MeshOut;
    let wp = u.object * vec4<f32>(pos, 1.0);
    o.clip = u.view_proj * wp;
    o.normal = (u.object * vec4<f32>(normal, 0.0)).xyz;
    o.world_z = wp.z;
    return o;
}

@fragment
fn fs_mesh(in: MeshOut) -> @location(0) vec4<f32> {
    if (u.params.y > 0.5 && (in.world_z < u.clip.x || in.world_z > u.clip.y)) {
        discard;
    }
    let n = normalize(in.normal);
    let l = normalize(u.light_dir.xyz);
    if (u.params.z < 0.5) {
        // Plain: lit from the eye. Two-sided: an inside-out or open mesh is still lit, so its
        // shape stays readable.
        let d = abs(dot(n, l)) * (1.0 - u.params.x) + u.params.x;
        return vec4<f32>(u.tint.rgb * d, 1.0);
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
    var c = u.tint.rgb * (sky + diffuse * 0.62) + vec3<f32>(spec);
    // Faces seen edge-on: a faint light edge on everything, and the rim colour around the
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

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct MeshVertex {
    pos: [f32; 3],
    normal: [f32; 3],
}

/// A coloured line endpoint, world space.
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
}

impl Geometry {
    fn key(&self) -> usize {
        match self {
            Geometry::Mesh(m) => Arc::as_ptr(m) as usize,
            Geometry::Supports(s) => Arc::as_ptr(s) as usize,
        }
    }

    fn vertices(&self) -> Vec<MeshVertex> {
        fn push(out: &mut Vec<MeshVertex>, mesh: &Mesh) {
            for t in &mesh.triangles {
                let normal = t.normal.to_array();
                out.extend(t.vertices.iter().map(|v| MeshVertex {
                    pos: v.to_array(),
                    normal,
                }));
            }
        }
        let mut out = Vec::new();
        match self {
            Geometry::Mesh(m) => push(&mut out, m),
            Geometry::Supports(s) => s.solids.iter().for_each(|m| push(&mut out, m)),
        }
        out
    }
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
    /// World z band left visible by the layer clip.
    pub clip_z: (f32, f32),
    pub background: [f64; 3],
}

struct GpuMesh {
    buffer: wgpu::Buffer,
    count: u32,
    /// Keeps the allocation alive, so its address cannot come to mean other geometry while
    /// this entry exists.
    _source: Geometry,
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
    line_pipeline: wgpu::RenderPipeline,
    overlay_pipeline: wgpu::RenderPipeline,
    meshes: HashMap<usize, GpuMesh>,
    /// One uniform buffer per draw, reused frame to frame; grows to the most draws seen.
    slots: Vec<Slot>,
    color_view: Option<wgpu::TextureView>,
    depth_view: Option<wgpu::TextureView>,
    tex_id: Option<egui::TextureId>,
    size: (u32, u32),
    format: wgpu::TextureFormat,
}

impl Renderer {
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
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("viewport-pl"),
            bind_group_layouts: &[Some(&bgl)],
            immediate_size: 0,
        });
        let attrs = |second: u32| {
            [
                wgpu::VertexAttribute {
                    format: wgpu::VertexFormat::Float32x3,
                    offset: 0,
                    shader_location: 0,
                },
                wgpu::VertexAttribute {
                    format: wgpu::VertexFormat::Float32x3,
                    offset: 12,
                    shader_location: second,
                },
            ]
        };
        let attributes = attrs(1);
        let vbl = || wgpu::VertexBufferLayout {
            array_stride: 24,
            step_mode: wgpu::VertexStepMode::Vertex,
            attributes: &attributes,
        };
        let mesh_pipeline = make_pipeline(
            &device,
            &layout,
            &shader,
            ("vs_mesh", "fs_mesh"),
            vbl(),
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
        Self {
            device,
            queue: rs.queue.clone(),
            bgl,
            mesh_pipeline,
            line_pipeline,
            overlay_pipeline,
            meshes: HashMap::new(),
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

        // Upload what is new, note what is in use, drop what was not drawn this frame.
        for m in self.meshes.values_mut() {
            m.used = false;
        }
        for d in &frame.draws {
            let key = d.geometry.key();
            if let Some(m) = self.meshes.get_mut(&key) {
                m.used = true;
                continue;
            }
            let vertices = d.geometry.vertices();
            if vertices.is_empty() {
                continue;
            }
            let buffer = self
                .device
                .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: Some("viewport-mesh"),
                    contents: bytemuck::cast_slice(&vertices),
                    usage: wgpu::BufferUsages::VERTEX,
                });
            self.meshes.insert(
                key,
                GpuMesh {
                    buffer,
                    count: vertices.len() as u32,
                    _source: d.geometry.clone(),
                    used: true,
                },
            );
        }
        self.meshes.retain(|_, m| m.used);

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
            let u = Uniforms {
                object: d.transform.to_cols_array_2d(),
                tint: [d.color[0], d.color[1], d.color[2], 1.0],
                params: match d.shading {
                    Shading::Lit | Shading::Selected => {
                        [0.22, 1.0, if frame.soft { 1.0 } else { 0.0 }, 0.0]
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
            pass.set_pipeline(&self.mesh_pipeline);
            for (i, d) in frame.draws.iter().enumerate() {
                let Some(m) = self.meshes.get(&d.geometry.key()) else {
                    continue;
                };
                pass.set_bind_group(0, &self.slots[i + 1].bind_group, &[]);
                pass.set_vertex_buffer(0, m.buffer.slice(..));
                pass.draw(0..m.count, 0..1);
            }
            if let Some(vb) = &overlay {
                pass.set_pipeline(&self.overlay_pipeline);
                pass.set_bind_group(0, &self.slots[0].bind_group, &[]);
                pass.set_vertex_buffer(0, vb.slice(..));
                pass.draw(0..frame.overlay_lines.len() as u32, 0..1);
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
        for entry in ["vs_mesh", "fs_mesh", "vs_line", "fs_line"] {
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
