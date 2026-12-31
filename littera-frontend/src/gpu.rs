//! wgpu renderer for the blood grid.
//!
//! One textured quad per background cell and one per glyph, drawn from a
//! packed RGBA atlas built with cosmic-text + swash. Rendering targets an
//! offscreen texture today (used by tests and the PNG snapshot); the same
//! pipeline draws into a window surface.

use std::collections::HashMap;

use bytemuck::{Pod, Zeroable};

use crate::render::{color_f32, GridRenderer, Theme};

/// Shape drawn for the cursor cell.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum CursorStyle {
    Block,
    Bar,
    Underline,
}
use crate::Cell;

const ATLAS_SIZE: u32 = 1024;

const SHADER: &str = r#"
struct VsOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
    @location(1) color: vec4<f32>,
    @location(2) mode: f32,
};

@group(0) @binding(0) var atlas_tex: texture_2d<f32>;
@group(0) @binding(1) var atlas_samp: sampler;

@vertex
fn vs(
    @location(0) pos: vec2<f32>,
    @location(1) uv: vec2<f32>,
    @location(2) color: vec4<f32>,
    @location(3) mode: f32,
) -> VsOut {
    var out: VsOut;
    out.pos = vec4<f32>(pos, 0.0, 1.0);
    out.uv = uv;
    out.color = color;
    out.mode = mode;
    return out;
}

@fragment
fn fs(in: VsOut) -> @location(0) vec4<f32> {
    let t = textureSample(atlas_tex, atlas_samp, in.uv);
    if (in.mode < 0.5) {
        // Coverage glyph: paint the foreground color through the alpha mask.
        return vec4<f32>(in.color.rgb, in.color.a * t.a);
    } else if (in.mode < 1.5) {
        // Color glyph (emoji): use the atlas pixels as they are.
        return vec4<f32>(t.rgb, t.a);
    }
    // Solid quad.
    return in.color;
}
"#;

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Vertex {
    pos: [f32; 2],
    uv: [f32; 2],
    color: [f32; 4],
    mode: f32,
}

#[derive(Clone, Copy)]
struct AtlasEntry {
    uv: [f32; 4],
    w: f32,
    h: f32,
    left: f32,
    top: f32,
    is_color: bool,
}

pub struct GpuRenderer {
    device: wgpu::Device,
    queue: wgpu::Queue,
    pipeline: wgpu::RenderPipeline,
    /// Kept alive for the bind group even though it is not read directly.
    #[allow(dead_code)]
    sampler: wgpu::Sampler,
    atlas_tex: wgpu::Texture,
    /// Kept alive for the bind group even though it is not read directly.
    #[allow(dead_code)]
    atlas_view: wgpu::TextureView,
    bind_group: wgpu::BindGroup,
    atlas_data: Vec<u8>,
    atlas_x: u32,
    atlas_y: u32,
    atlas_row_h: u32,
    atlas_dirty: bool,
    glyphs: HashMap<char, Option<AtlasEntry>>,
    vertex_buf: Option<(wgpu::Buffer, u64)>,
    raster: GridRenderer,
    cursor: Option<(usize, usize)>,
    selection: Option<(usize, usize, usize, usize)>,
    /// The surface is an sRGB format, so vertex colors go in linear light.
    srgb: bool,
    /// Margin between the window edge and the first cell, in physical pixels.
    padding: (f32, f32),
    cursor_style: CursorStyle,
    /// Font inputs kept so zoom can rebuild the raster and atlas.
    font_family: String,
    font_size: f32,
    scale: f32,
}

impl GpuRenderer {
    pub fn new(family: &str, font_size: f32, scale: f32) -> Option<GpuRenderer> {
        let instance =
            wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle_from_env());
        let adapter =
            pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default()))
                .ok()?;
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("littera-frontend-device"),
            ..Default::default()
        }))
        .ok()?;
        GpuRenderer::from_device(
            device,
            queue,
            family,
            font_size,
            scale,
            wgpu::TextureFormat::Rgba8Unorm,
        )
    }

    /// Build the renderer on an existing device, as used by the window path
    /// where the device has to match the surface's adapter.
    pub fn from_device(
        device: wgpu::Device,
        queue: wgpu::Queue,
        family: &str,
        font_size: f32,
        scale: f32,
        format: wgpu::TextureFormat,
    ) -> Option<GpuRenderer> {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("littera-frontend-shader"),
            source: wgpu::ShaderSource::Wgsl(SHADER.into()),
        });

        let bind_group_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("littera-frontend-bgl"),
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

        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("littera-frontend-layout"),
            bind_group_layouts: &[Some(&bind_group_layout)],
            immediate_size: 0,
        });

        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("littera-frontend-pipeline"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs"),
                compilation_options: Default::default(),
                buffers: &[Some(wgpu::VertexBufferLayout {
                    array_stride: std::mem::size_of::<Vertex>() as u64,
                    step_mode: wgpu::VertexStepMode::Vertex,
                    attributes: &wgpu::vertex_attr_array![
                        0 => Float32x2,
                        1 => Float32x2,
                        2 => Float32x4,
                        3 => Float32
                    ],
                })],
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview_mask: None,
            cache: None,
        });

        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("littera-frontend-sampler"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });

        let (atlas_tex, atlas_view) = Self::create_atlas(&device);
        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("littera-frontend-bg"),
            layout: &bind_group_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&atlas_view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&sampler),
                },
            ],
        });

        let mut atlas_data = vec![0u8; (ATLAS_SIZE * ATLAS_SIZE * 4) as usize];
        // Texel (0,0) is solid white for quad fills.
        atlas_data[0] = 0xff;
        atlas_data[1] = 0xff;
        atlas_data[2] = 0xff;
        atlas_data[3] = 0xff;

        Some(GpuRenderer {
            device,
            queue,
            pipeline,
            sampler,
            atlas_tex,
            atlas_view,
            bind_group,
            atlas_data,
            atlas_x: 1,
            atlas_y: 0,
            atlas_row_h: 1,
            atlas_dirty: true,
            glyphs: HashMap::new(),
            vertex_buf: None,
            raster: GridRenderer::new(family, font_size, scale),
            cursor: None,
            selection: None,
            srgb: matches!(
                format,
                wgpu::TextureFormat::Bgra8UnormSrgb | wgpu::TextureFormat::Rgba8UnormSrgb
            ),
            padding: (0.0, 0.0),
            cursor_style: CursorStyle::Block,
            font_family: family.to_string(),
            font_size,
            scale,
        })
    }

    fn create_atlas(device: &wgpu::Device) -> (wgpu::Texture, wgpu::TextureView) {
        let tex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("littera-frontend-atlas"),
            size: wgpu::Extent3d {
                width: ATLAS_SIZE,
                height: ATLAS_SIZE,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
            texture_binding_view_dimension: None,
        });
        let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
        (tex, view)
    }

    pub fn cell_size(&self) -> (f32, f32) {
        self.raster.cell_size()
    }

    /// Show the block cursor at this (row, col), or hide it with None.
    pub fn set_cursor(&mut self, cursor: Option<(usize, usize)>) {
        self.cursor = cursor;
    }

    /// Margin around the grid, in physical pixels.
    pub fn set_padding(&mut self, x: f32, y: f32) {
        self.padding = (x.max(0.0), y.max(0.0));
    }

    /// Shape of the cursor.
    pub fn set_cursor_style(&mut self, style: CursorStyle) {
        self.cursor_style = style;
    }

    /// Current logical font size.
    pub fn font_size(&self) -> f32 {
        self.font_size
    }

    /// Change the font size, rebuilding the raster metrics and the glyph atlas.
    pub fn set_font_size(&mut self, font_size: f32, scale: f32) {
        let family = self.font_family.clone();
        self.set_font(&family, font_size, scale);
    }

    /// Change family and size, rebuilding the raster metrics and glyph atlas.
    pub fn set_font(&mut self, family: &str, font_size: f32, scale: f32) {
        if family == self.font_family
            && (font_size - self.font_size).abs() < f32::EPSILON
            && (scale - self.scale).abs() < 1e-6
        {
            return;
        }
        self.font_family = family.to_string();
        self.font_size = font_size;
        self.scale = scale;
        self.raster = GridRenderer::new(&self.font_family, font_size, scale);
        // Glyph bitmaps are size specific: drop the cache and start a fresh atlas
        // (texel 0 stays the solid white fill used by quads).
        self.glyphs.clear();
        for byte in self.atlas_data.iter_mut() {
            *byte = 0;
        }
        self.atlas_data[0] = 0xff;
        self.atlas_data[1] = 0xff;
        self.atlas_data[2] = 0xff;
        self.atlas_data[3] = 0xff;
        self.atlas_x = 1;
        self.atlas_y = 0;
        self.atlas_row_h = 1;
        self.atlas_dirty = true;
    }

    /// Highlight a selection: (start_row, start_col, end_row, end_col).
    pub fn set_selection(&mut self, selection: Option<(usize, usize, usize, usize)>) {
        self.selection = selection;
    }

    /// Rasterize a character into the atlas on demand.
    fn ensure_glyph(&mut self, ch: char) -> Option<AtlasEntry> {
        if let Some(entry) = self.glyphs.get(&ch) {
            return *entry;
        }
        let Some(glyph) = self.raster.rasterize(ch) else {
            self.glyphs.insert(ch, None);
            return None;
        };
        let (w, h) = (glyph.w, glyph.h);
        if self.atlas_x + w > ATLAS_SIZE {
            self.atlas_x = 0;
            self.atlas_y += self.atlas_row_h + 2;
            self.atlas_row_h = 0;
        }
        if self.atlas_y + h > ATLAS_SIZE {
            self.glyphs.insert(ch, None);
            return None;
        }
        let (ax, ay) = (self.atlas_x, self.atlas_y);
        for row in 0..h {
            let dst = (((ay + row) * ATLAS_SIZE + ax) * 4) as usize;
            let src = (row * w * 4) as usize;
            let len = (w * 4) as usize;
            self.atlas_data[dst..dst + len].copy_from_slice(&glyph.data[src..src + len]);
        }
        self.atlas_x += w + 2;
        self.atlas_row_h = self.atlas_row_h.max(h);
        self.atlas_dirty = true;

        let inv = 1.0 / ATLAS_SIZE as f32;
        let entry = AtlasEntry {
            uv: [
                ax as f32 * inv,
                ay as f32 * inv,
                (ax + w) as f32 * inv,
                (ay + h) as f32 * inv,
            ],
            w: w as f32,
            h: h as f32,
            left: glyph.left as f32,
            top: glyph.top as f32,
            is_color: glyph.is_color,
        };
        self.glyphs.insert(ch, Some(entry));
        Some(entry)
    }

    fn upload_atlas_if_dirty(&mut self) {
        if !self.atlas_dirty {
            return;
        }
        self.queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &self.atlas_tex,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            &self.atlas_data,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(ATLAS_SIZE * 4),
                rows_per_image: Some(ATLAS_SIZE),
            },
            wgpu::Extent3d {
                width: ATLAS_SIZE,
                height: ATLAS_SIZE,
                depth_or_array_layers: 1,
            },
        );
        self.atlas_dirty = false;
    }

    /// Draw the grid into a fresh offscreen texture and read the pixels back.
    fn frame_vertices(
        &mut self,
        cells: &[Cell],
        cols: usize,
        rows: usize,
        theme: Theme,
        width: u32,
        height: u32,
    ) -> (Vec<Vertex>, [f32; 4]) {
        let (cell_w, cell_h) = self.raster.cell_size();

        // Collect the glyph set for this frame before building vertices.
        for cell in cells.iter() {
            if let Some(ch) = char::from_u32(cell.ch) {
                if ch != ' ' && ch != '\0' {
                    let _ = self.ensure_glyph(ch);
                }
            }
        }
        self.upload_atlas_if_dirty();

        let srgb = self.srgb;
        let bg = color_f32(theme.bg, srgb);
        let fg = color_f32(theme.fg, srgb);
        let selection_color = color_f32(theme.selection, srgb);
        let cursor_color = color_f32(theme.cursor, srgb);

        let screen = (width as f32, height as f32);
        let mut verts: Vec<Vertex> = Vec::with_capacity(cells.len() * 6);
        let white_uv = [0.5 / ATLAS_SIZE as f32, 0.5 / ATLAS_SIZE as f32];

        let (pad_x, pad_y) = self.padding;
        for row in 0..rows {
            for col in 0..cols {
                let cell = cells[row * cols + col];
                let x = pad_x + col as f32 * cell_w;
                let y = pad_y + row as f32 * cell_h;

                let selected = match self.selection {
                    Some((sr, sc, er, ec)) => {
                        let (sr, sc, er, ec) = if (er, ec) < (sr, sc) {
                            (er, ec, sr, sc)
                        } else {
                            (sr, sc, er, ec)
                        };
                        (row > sr || (row == sr && col >= sc))
                            && (row < er || (row == er && col <= ec))
                    }
                    None => false,
                };
                let is_cursor = self.cursor == Some((row, col)) && !selected;
                let inverse = (cell.flags & 8) != 0;
                let eff_bg = if inverse { cell.fg } else { cell.bg };
                let eff_fg = if inverse { cell.bg } else { cell.fg };

                if selected {
                    push_quad(
                        &mut verts,
                        (x, y, cell_w, cell_h),
                        [white_uv[0], white_uv[1], white_uv[0], white_uv[1]],
                        selection_color,
                        2.0,
                        screen,
                    );
                }
                if is_cursor {
                    let rect = match self.cursor_style {
                        CursorStyle::Block => (x, y, cell_w, cell_h),
                        CursorStyle::Bar => (x, y, (cell_w * 0.2).max(2.0), cell_h),
                        CursorStyle::Underline => (x, y + cell_h - 2.0, cell_w, 2.0),
                    };
                    push_quad(
                        &mut verts,
                        rect,
                        [white_uv[0], white_uv[1], white_uv[0], white_uv[1]],
                        cursor_color,
                        2.0,
                        screen,
                    );
                }

                // Background: only needed when it differs from the clear color.
                if eff_bg != 0 || inverse {
                    let color = if eff_bg != 0 {
                        color_f32(unpack_rgb(eff_bg), srgb)
                    } else {
                        // Inverse with default background: use the theme foreground.
                        fg
                    };
                    push_quad(
                        &mut verts,
                        (x, y, cell_w, cell_h),
                        [white_uv[0], white_uv[1], white_uv[0], white_uv[1]],
                        color,
                        2.0,
                        screen,
                    );
                }

                let Some(ch) = char::from_u32(cell.ch) else {
                    continue;
                };
                if ch == ' ' || ch == '\0' {
                    continue;
                }
                let Some(entry) = self.glyphs.get(&ch).copied().flatten() else {
                    continue;
                };
                let baseline = y + self.raster.ascent();
                let gx = x + entry.left;
                let gy = baseline - entry.top;
                let color = if entry.is_color {
                    [1.0, 1.0, 1.0, 1.0]
                } else if is_cursor && self.cursor_style == CursorStyle::Block {
                    bg
                } else if eff_fg != 0 {
                    color_f32(unpack_rgb(eff_fg), srgb)
                } else if inverse {
                    // Inverse with default fg: paint with the theme background.
                    [bg[0], bg[1], bg[2], 1.0]
                } else {
                    fg
                };
                push_quad(
                    &mut verts,
                    (gx, gy, entry.w, entry.h),
                    entry.uv,
                    color,
                    if entry.is_color { 1.0 } else { 0.0 },
                    screen,
                );
            }
        }
        (verts, bg)
    }

    /// Draw the grid into a fresh offscreen texture and read the pixels back.
    pub fn render_to_rgba(
        &mut self,
        cells: &[Cell],
        cols: usize,
        rows: usize,
        theme: Theme,
    ) -> (u32, u32, Vec<u8>) {
        let (cell_w, cell_h) = self.raster.cell_size();
        let width = (cell_w * cols as f32).ceil().max(1.0) as u32;
        let height = (cell_h * rows as f32).ceil().max(1.0) as u32;
        let (verts, bg) = self.frame_vertices(cells, cols, rows, theme, width, height);

        let target = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("littera-frontend-target"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
            texture_binding_view_dimension: None,
        });
        let view = target.create_view(&wgpu::TextureViewDescriptor::default());

        if !verts.is_empty() {
            let bytes = bytemuck::cast_slice(&verts);
            let needed = bytes.len() as u64;
            let cap = self
                .vertex_buf
                .as_ref()
                .map(|(_, c)| *c)
                .unwrap_or(0)
                .max(needed);
            if self.vertex_buf.as_ref().map(|(_, c)| *c).unwrap_or(0) < needed {
                let buf = self.device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("littera-frontend-verts"),
                    size: cap,
                    usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                });
                self.vertex_buf = Some((buf, cap));
            }
            if let Some((buf, _)) = &self.vertex_buf {
                self.queue.write_buffer(buf, 0, bytes);
            }
        }

        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor { label: None });
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("littera-frontend-pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color {
                            r: bg[0] as f64,
                            g: bg[1] as f64,
                            b: bg[2] as f64,
                            a: 1.0,
                        }),
                        store: wgpu::StoreOp::Store,
                    },
                    depth_slice: None,
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            if !verts.is_empty() {
                if let Some((buf, _)) = &self.vertex_buf {
                    pass.set_pipeline(&self.pipeline);
                    pass.set_bind_group(0, &self.bind_group, &[]);
                    pass.set_vertex_buffer(0, buf.slice(..));
                    pass.draw(0..verts.len() as u32, 0..1);
                }
            }
        }

        let bytes_per_row = (width * 4).div_ceil(256) * 256;
        let readback = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("littera-frontend-readback"),
            size: bytes_per_row as u64 * height as u64,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        encoder.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture: &target,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &readback,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(bytes_per_row),
                    rows_per_image: Some(height),
                },
            },
            wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
        );
        self.queue.submit(std::iter::once(encoder.finish()));

        let slice = readback.slice(..);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |res| {
            let _ = tx.send(res);
        });
        let _ = self.device.poll(wgpu::PollType::wait_indefinitely());
        let _ = rx.recv();
        let data = slice.get_mapped_range().expect("mapped range");

        let mut out = Vec::with_capacity((width * height * 4) as usize);
        for y in 0..height as usize {
            let start = y * bytes_per_row as usize;
            out.extend_from_slice(&data[start..start + width as usize * 4]);
        }
        drop(data);
        readback.unmap();

        (width, height, out)
    }
    pub fn device(&self) -> &wgpu::Device {
        &self.device
    }

    pub fn queue(&self) -> &wgpu::Queue {
        &self.queue
    }

    /// Draw the grid into a surface or texture view sized `width` x `height`.
    pub fn render_to_view(
        &mut self,
        view: &wgpu::TextureView,
        width: u32,
        height: u32,
        cells: &[Cell],
        cols: usize,
        rows: usize,
        theme: Theme,
    ) {
        let (verts, bg) = self.frame_vertices(cells, cols, rows, theme, width, height);
        if !verts.is_empty() {
            let bytes = bytemuck::cast_slice(&verts);
            let needed = bytes.len() as u64;
            if self.vertex_buf.as_ref().map(|(_, c)| *c).unwrap_or(0) < needed {
                let cap = needed.next_power_of_two();
                let buf = self.device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("littera-frontend-verts"),
                    size: cap,
                    usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                });
                self.vertex_buf = Some((buf, cap));
            }
            if let Some((buf, _)) = &self.vertex_buf {
                self.queue.write_buffer(buf, 0, bytes);
            }
        }

        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor { label: None });
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("littera-frontend-window-pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color {
                            r: bg[0] as f64,
                            g: bg[1] as f64,
                            b: bg[2] as f64,
                            a: 1.0,
                        }),
                        store: wgpu::StoreOp::Store,
                    },
                    depth_slice: None,
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            if !verts.is_empty() {
                if let Some((buf, _)) = &self.vertex_buf {
                    pass.set_pipeline(&self.pipeline);
                    pass.set_bind_group(0, &self.bind_group, &[]);
                    pass.set_vertex_buffer(0, buf.slice(..));
                    pass.draw(0..verts.len() as u32, 0..1);
                }
            }
        }
        self.queue.submit(std::iter::once(encoder.finish()));
    }
}

fn unpack_rgb(v: u32) -> [u8; 3] {
    [
        ((v >> 16) & 0xff) as u8,
        ((v >> 8) & 0xff) as u8,
        (v & 0xff) as u8,
    ]
}

fn to_ndc(x: f32, y: f32, screen_w: f32, screen_h: f32) -> [f32; 2] {
    [x / screen_w * 2.0 - 1.0, 1.0 - y / screen_h * 2.0]
}

fn push_quad(
    verts: &mut Vec<Vertex>,
    rect: (f32, f32, f32, f32),
    uv: [f32; 4],
    color: [f32; 4],
    mode: f32,
    screen: (f32, f32),
) {
    let (x, y, w, h) = rect;
    let (u0, v0, u1, v1) = (uv[0], uv[1], uv[2], uv[3]);
    let tl = Vertex {
        pos: to_ndc(x, y, screen.0, screen.1),
        uv: [u0, v0],
        color,
        mode,
    };
    let tr = Vertex {
        pos: to_ndc(x + w, y, screen.0, screen.1),
        uv: [u1, v0],
        color,
        mode,
    };
    let br = Vertex {
        pos: to_ndc(x + w, y + h, screen.0, screen.1),
        uv: [u1, v1],
        color,
        mode,
    };
    let bl = Vertex {
        pos: to_ndc(x, y + h, screen.0, screen.1),
        uv: [u0, v1],
        color,
        mode,
    };
    verts.extend_from_slice(&[tl, tr, br, tl, br, bl]);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Runtime, Terminal};

    fn ink_count(rgba: &[u8], bg: [u8; 3]) -> usize {
        rgba.chunks_exact(4)
            .filter(|px| {
                (px[0] as i32 - bg[0] as i32).abs() > 8
                    || (px[1] as i32 - bg[1] as i32).abs() > 8
                    || (px[2] as i32 - bg[2] as i32).abs() > 8
            })
            .count()
    }

    #[test]
    fn footer_row_paints_the_selection_background() {
        let _rt = Runtime::enter();
        let mut term = Terminal::new(2, 12);
        term.feed(b"abc");
        let grid = term.snapshot();
        let theme = Theme::default();
        // Replace the last row with a footer (search prompt).
        let footer = crate::window::Footer {
            text: "/abc".into(),
            cursor: 4,
            right: "match".into(),
        };
        let sel = ((theme.selection[0] as u32) << 16)
            | ((theme.selection[1] as u32) << 8)
            | theme.selection[2] as u32;
        let fg = ((theme.fg[0] as u32) << 16) | ((theme.fg[1] as u32) << 8) | theme.fg[2] as u32;
        let cur = ((theme.cursor[0] as u32) << 16)
            | ((theme.cursor[1] as u32) << 8)
            | theme.cursor[2] as u32;
        let row = crate::window::footer_cells(&footer, 12, fg, sel, cur);
        let mut cells = grid.clone();
        for (i, cell) in row.iter().enumerate() {
            cells[12 + i] = *cell;
        }
        let Some(mut gpu) = GpuRenderer::new("DejaVu Sans Mono", 14.0, 1.0) else {
            return;
        };
        let (w, h, rgba) = gpu.render_to_rgba(&cells, 12, 2, theme);
        let (cw, ch) = gpu.cell_size();
        // A pixel in the middle of the footer row, away from the glyphs.
        let x = (cw as u32 * 8).max(1).min(w - 1);
        let y = (h - ch as u32 / 2).max(0).min(h - 1);
        let i = ((y * w + x) * 4) as usize;
        let px = [rgba[i], rgba[i + 1], rgba[i + 2]];
        let d = |a: u8, b: u8| (a as i32 - b as i32).abs();
        assert!(
            d(px[0], theme.selection[0]) <= 2
                && d(px[1], theme.selection[1]) <= 2
                && d(px[2], theme.selection[2]) <= 2,
            "footer background {px:?} should match the selection colour {:?}",
            theme.selection
        );
    }

    #[test]
    fn osc4_palette_colour_reaches_the_pixels() {
        let _rt = Runtime::enter();
        let mut term = Terminal::new(2, 8);
        // Repaint palette entry 1 as orange and draw a full block in colour 31.
        term.feed("\x1b]4;1;#ff8800\x07\x1b[31m\u{2588}\u{2588}\u{2588}\x1b[0m".as_bytes());
        let cells = term.snapshot();
        let Some(mut gpu) = GpuRenderer::new("DejaVu Sans Mono", 14.0, 1.0) else {
            return;
        };
        let theme = Theme::default();
        let (w, _h, rgba) = gpu.render_to_rgba(&cells, 8, 2, theme);
        let target = [0xffu8, 0x88, 0x00];
        let hits = rgba
            .chunks_exact(4)
            .filter(|px| {
                (px[0] as i32 - target[0] as i32).abs() <= 2
                    && (px[1] as i32 - target[1] as i32).abs() <= 2
                    && (px[2] as i32 - target[2] as i32).abs() <= 2
            })
            .count();
        assert!(
            hits > 20,
            "expected orange blocks in the render, found {hits} pixels (w={w})"
        );
    }

    #[test]
    fn font_size_change_rebuilds_metrics_and_keeps_rendering() {
        let _rt = Runtime::enter();
        let mut term = Terminal::new(2, 10);
        term.feed(b"AAA");
        let cells = term.snapshot();
        let Some(mut gpu) = GpuRenderer::new("DejaVu Sans Mono", 14.0, 1.0) else {
            return;
        };
        let (w14, h14) = gpu.cell_size();
        gpu.set_font_size(24.0, 1.0);
        let (w24, h24) = gpu.cell_size();
        assert!(
            w24 > w14,
            "cell width should grow with the font ({w14} -> {w24})"
        );
        assert!(
            h24 > h14,
            "cell height should grow with the font ({h14} -> {h24})"
        );
        assert_eq!(gpu.font_size(), 24.0);
        let theme = Theme::default();
        let (w, h, rgba) = gpu.render_to_rgba(&cells, 10, 2, theme);
        assert!(
            ink_count(&rgba, theme.bg) > 20,
            "glyphs must still render after zoom"
        );
        assert_eq!(rgba.len(), (w * h * 4) as usize);
    }

    #[test]
    fn padding_leaves_a_margin_around_the_grid() {
        let _rt = Runtime::enter();
        let mut term = Terminal::new(2, 8);
        term.feed(b"XXXX");
        let cells = term.snapshot();
        let Some(mut gpu) = GpuRenderer::new("DejaVu Sans Mono", 14.0, 1.0) else {
            return;
        };
        let theme = Theme::default();
        gpu.set_padding(12.0, 12.0);
        let (w, h, rgba) = gpu.render_to_rgba(&cells, 8, 2, theme);
        // Nothing painted in the 12px margin on the left or the top.
        let margin_is_bg = |x0: u32, x1: u32, y0: u32, y1: u32| {
            (y0..y1).all(|y| {
                (x0..x1).all(|x| {
                    let i = ((y * w + x) * 4) as usize;
                    rgba[i] == theme.bg[0]
                        && rgba[i + 1] == theme.bg[1]
                        && rgba[i + 2] == theme.bg[2]
                })
            })
        };
        assert!(margin_is_bg(0, 12, 0, h), "left margin should be empty");
        assert!(margin_is_bg(0, w, 0, 12), "top margin should be empty");
        // The text is painted past the padding.
        let ink_in_grid = (0..h)
            .flat_map(|y| (12..w).map(move |x| (x, y)))
            .filter(|&(x, y)| {
                let i = ((y * w + x) * 4) as usize;
                rgba[i] as i32 != theme.bg[0] as i32
            })
            .count();
        assert!(ink_in_grid > 20, "expected glyphs inside the padded grid");
    }

    #[test]
    fn cursor_styles_draw_different_ink() {
        let _rt = Runtime::enter();
        let mut term = Terminal::new(2, 8);
        term.feed(b" ");
        let cells = term.snapshot();
        let Some(mut gpu) = GpuRenderer::new("DejaVu Sans Mono", 14.0, 1.0) else {
            return;
        };
        let theme = Theme::default();
        gpu.set_cursor(Some((0, 0)));
        gpu.set_cursor_style(CursorStyle::Block);
        let (.., block) = gpu.render_to_rgba(&cells, 8, 2, theme);
        gpu.set_cursor_style(CursorStyle::Bar);
        let (.., bar) = gpu.render_to_rgba(&cells, 8, 2, theme);
        gpu.set_cursor_style(CursorStyle::Underline);
        let (.., underline) = gpu.render_to_rgba(&cells, 8, 2, theme);
        let a = ink_count(&block, theme.bg);
        let b = ink_count(&bar, theme.bg);
        let c = ink_count(&underline, theme.bg);
        assert!(
            a > b,
            "block cursor should cover more than a bar ({a} vs {b})"
        );
        assert!(
            a > c,
            "block cursor should cover more than an underline ({a} vs {c})"
        );
        assert!(b > 0 && c > 0);
    }

    #[test]
    fn gpu_pipeline_draws_glyphs_from_blood_cells() {
        let _rt = Runtime::enter();
        let mut term = Terminal::new(4, 16);
        term.feed(b"Hi");
        let cells = term.snapshot();

        let Some(mut gpu) = GpuRenderer::new("DejaVu Sans Mono", 14.0, 1.0) else {
            eprintln!("no wgpu adapter available, skipping GPU test");
            return;
        };
        let theme = Theme::default();
        let (w, h, rgba) = gpu.render_to_rgba(&cells, 16, 4, theme);
        assert_eq!(rgba.len(), (w * h * 4) as usize);
        let ink = ink_count(&rgba, theme.bg);
        assert!(
            ink > 20,
            "expected glyph pixels from the GPU pipeline, got {ink}"
        );

        // The bottom row is empty, so its band must stay background.
        let last_row_start = (w as usize) * 4 * ((h as usize) * 3 / 4 + 2);
        let last_row = &rgba[last_row_start..last_row_start + (w as usize) * 4];
        assert_eq!(ink_count(last_row, theme.bg), 0);
    }

    #[test]
    fn gpu_frame_is_stable_across_draws() {
        let _rt = Runtime::enter();
        let mut term = Terminal::new(2, 8);
        term.feed(b"aa");
        let cells = term.snapshot();
        let Some(mut gpu) = GpuRenderer::new("DejaVu Sans Mono", 14.0, 1.0) else {
            eprintln!("no wgpu adapter available, skipping GPU test");
            return;
        };
        let theme = Theme::default();
        let (_, _, first) = gpu.render_to_rgba(&cells, 8, 2, theme);
        let (_, _, second) = gpu.render_to_rgba(&cells, 8, 2, theme);
        assert_eq!(first, second, "repeated draws of the same grid must match");
    }
}
