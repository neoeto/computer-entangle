use std::collections::HashMap;
use std::sync::Arc;

use bytemuck::{Pod, Zeroable};
use entangle_media::{DecodedFrame, FramePixels};
use iced::widget::shader::{self, Viewport};
use iced::{Rectangle, wgpu};

/// How the remote desktop frame is mapped onto the local viewer canvas.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ViewScaleMode {
    /// Aspect-ratio-preserving fit, snapped to integer physical pixels with bicubic/supersampled filtering.
    #[default]
    Fit,
    /// Exact 1:1 physical pixel mapping (zero resampling blur); pans smoothly when remote frame > canvas.
    Original,
    /// Stretch to fill the entire canvas.
    Stretch,
}

impl ViewScaleMode {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Fit => "等比",
            Self::Original => "1:1",
            Self::Stretch => "铺满",
        }
    }

    pub const fn next(self) -> Self {
        match self {
            Self::Fit => Self::Original,
            Self::Original => Self::Stretch,
            Self::Stretch => Self::Fit,
        }
    }
}

/// Geometry of the rendered video quad inside the canvas, shared between the GPU shader and mouse mapper.
#[derive(Debug, Clone, Copy)]
pub struct VideoViewportLayout {
    /// Quad top-left X in physical pixels relative to canvas origin.
    pub pad_x: f32,
    /// Quad top-left Y in physical pixels relative to canvas origin.
    pub pad_y: f32,
    /// Quad width in physical pixels (integer-snapped).
    pub dst_w: f32,
    /// Quad height in physical pixels (integer-snapped).
    pub dst_h: f32,
    /// Visible normalized UV crop rectangle `(u_min, v_min, u_max, v_max)`.
    pub uv_rect: [f32; 4],
    /// NDC scale `(scale_x, scale_y)`.
    pub ndc_scale: (f32, f32),
    /// NDC center offset `(offset_x, offset_y)`.
    pub ndc_offset: (f32, f32),
}

/// Compute exact integer-physical-pixel quad layout and UV crop rectangle for any view mode & pan.
/// `pan` is in `[0.0..=1.0]` along each axis (0.5 = centered) and only applies when the source
/// frame exceeds the canvas in `Original` mode.
pub fn compute_video_layout(
    phys_canvas_w: f32,
    phys_canvas_h: f32,
    video_w: f32,
    video_h: f32,
    scale_mode: ViewScaleMode,
    pan: (f32, f32),
) -> VideoViewportLayout {
    let cw = phys_canvas_w.round().max(1.0);
    let ch = phys_canvas_h.round().max(1.0);
    let vw = video_w.max(1.0);
    let vh = video_h.max(1.0);

    let (dst_w, dst_h, uv_rect) = match scale_mode {
        ViewScaleMode::Stretch => (cw, ch, [0.0, 0.0, 1.0, 1.0]),
        ViewScaleMode::Fit => {
            let (sx, sy) = compute_fit_scales(cw, ch, vw, vh);
            // Snap destination size to exact integer physical pixels to eliminate half-pixel blur
            let dw = (cw * sx).round().clamp(1.0, cw);
            let dh = (ch * sy).round().clamp(1.0, ch);
            (dw, dh, [0.0, 0.0, 1.0, 1.0])
        }
        ViewScaleMode::Original => {
            // Exact 1:1 physical pixel mapping!
            let dw = vw.min(cw).round().max(1.0);
            let dh = vh.min(ch).round().max(1.0);

            let vis_u = (dw / vw).clamp(0.0, 1.0);
            let vis_v = (dh / vh).clamp(0.0, 1.0);

            // Snap source scroll offset to exact integer source texels for zero subpixel shimmer!
            let max_scroll_x = (vw - dw).max(0.0);
            let max_scroll_y = (vh - dh).max(0.0);
            let scroll_x = (max_scroll_x * pan.0.clamp(0.0, 1.0)).round();
            let scroll_y = (max_scroll_y * pan.1.clamp(0.0, 1.0)).round();

            let u0 = (scroll_x / vw).clamp(0.0, 1.0 - vis_u);
            let v0 = (scroll_y / vh).clamp(0.0, 1.0 - vis_v);
            (dw, dh, [u0, v0, u0 + vis_u, v0 + vis_v])
        }
    };

    // Snap quad origin to exact integer physical pixels
    let pad_x = ((cw - dst_w) * 0.5).floor().max(0.0);
    let pad_y = ((ch - dst_h) * 0.5).floor().max(0.0);

    let ndc_scale_x = dst_w / cw;
    let ndc_scale_y = dst_h / ch;
    let center_x = pad_x + dst_w * 0.5;
    let center_y = pad_y + dst_h * 0.5;
    let ndc_offset_x = (center_x / cw) * 2.0 - 1.0;
    let ndc_offset_y = 1.0 - (center_y / ch) * 2.0;

    VideoViewportLayout {
        pad_x,
        pad_y,
        dst_w,
        dst_h,
        uv_rect,
        ndc_scale: (ndc_scale_x, ndc_scale_y),
        ndc_offset: (ndc_offset_x, ndc_offset_y),
    }
}

/// Premultiplied RGBA annotation overlay bitmap composited onto the remote video quad.
#[derive(Debug)]
pub struct AnnotationOverlayFrame {
    pub version: u64,
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable)]
struct ShaderUniforms {
    scale_x: f32,
    scale_y: f32,
    offset_x: f32,
    offset_y: f32,
    tex_size: [f32; 2],
    dst_size: [f32; 2],
    uv_rect: [f32; 4],
    mode: u32,
    filter_mode: u32,
    sharpen_strength: f32,
    has_annot: u32,
}

struct SessionGpuResources {
    width: u32,
    height: u32,
    uv_full_res: bool,
    last_frame_id: u64,
    annot_width: u32,
    annot_height: u32,
    last_annot_version: u64,
    tex_y: wgpu::Texture,
    tex_uv: wgpu::Texture,
    tex_rgba: wgpu::Texture,
    tex_annot: wgpu::Texture,
    uniform_buf: wgpu::Buffer,
    bind_group: wgpu::BindGroup,
}

/// Persistent GPU render pipeline owned by `iced_wgpu` across all frames.
/// Reuses per-session textures so 60 FPS video updates cause zero GPU allocation churn.
pub struct VideoCanvasPipeline {
    render_pipeline: wgpu::RenderPipeline,
    bind_group_layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    sessions: HashMap<u64, SessionGpuResources>,
}

impl shader::Pipeline for VideoCanvasPipeline {
    fn new(
        device: &wgpu::Device,
        _queue: &wgpu::Queue,
        format: wgpu::TextureFormat,
    ) -> Self {
        let shader_mod = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("entangle-nv12-shader"),
            source: wgpu::ShaderSource::Wgsl(include_str!("nv12.wgsl").into()),
        });

        let bind_group_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("entangle-video-bgl"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 3,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 4,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 5,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
            ],
        });

        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("entangle-video-pipeline-layout"),
            bind_group_layouts: &[&bind_group_layout],
            push_constant_ranges: &[],
        });

        let render_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("entangle-video-pipeline"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &shader_mod,
                entry_point: Some("vs_main"),
                buffers: &[],
                compilation_options: wgpu::PipelineCompilationOptions::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader_mod,
                entry_point: Some("fs_main"),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: Some(wgpu::BlendState::REPLACE),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
                compilation_options: wgpu::PipelineCompilationOptions::default(),
            }),
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleList,
                ..Default::default()
            },
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview: None,
            cache: None,
        });

        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("entangle-video-sampler"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::FilterMode::Nearest,
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            ..Default::default()
        });

        Self {
            render_pipeline,
            bind_group_layout,
            sampler,
            sessions: HashMap::new(),
        }
    }
}

impl VideoCanvasPipeline {
    fn ensure_session_resources(
        &mut self,
        device: &wgpu::Device,
        session_key: u64,
        width: u32,
        height: u32,
        uv_full_res: bool,
    ) -> &mut SessionGpuResources {
        let w = width.max(2) & !1;
        let h = height.max(2) & !1;

        let needs_create = match self.sessions.get(&session_key) {
            Some(res) => res.width != w || res.height != h || res.uv_full_res != uv_full_res,
            None => true,
        };

        if needs_create {
            let tex_y = device.create_texture(&wgpu::TextureDescriptor {
                label: Some("entangle-y-plane"),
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

            let (uv_w, uv_h) = if uv_full_res {
                (w, h)
            } else {
                ((w / 2).max(1), (h / 2).max(1))
            };
            let tex_uv = device.create_texture(&wgpu::TextureDescriptor {
                label: Some("entangle-uv-plane"),
                size: wgpu::Extent3d {
                    width: uv_w,
                    height: uv_h,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rg8Unorm,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            });

            let tex_rgba = device.create_texture(&wgpu::TextureDescriptor {
                label: Some("entangle-rgba-plane"),
                size: wgpu::Extent3d {
                    width: w,
                    height: h,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8Unorm,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            });

            let tex_annot = create_annot_texture(device, 1, 1);

            let uniform_buf = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("entangle-video-uniforms"),
                size: std::mem::size_of::<ShaderUniforms>() as u64,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });

            let bind_group = build_session_bind_group(
                device,
                &self.bind_group_layout,
                &self.sampler,
                &uniform_buf,
                &tex_y,
                &tex_uv,
                &tex_rgba,
                &tex_annot,
            );

            self.sessions.insert(
                session_key,
                SessionGpuResources {
                    width: w,
                    height: h,
                    uv_full_res,
                    last_frame_id: 0,
                    annot_width: 1,
                    annot_height: 1,
                    last_annot_version: 0,
                    tex_y,
                    tex_uv,
                    tex_rgba,
                    tex_annot,
                    uniform_buf,
                    bind_group,
                },
            );
        }

        self.sessions.get_mut(&session_key).unwrap()
    }

    fn upload_annotation(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        session_key: u64,
        annot: &AnnotationOverlayFrame,
    ) -> bool {
        let Some(res) = self.sessions.get_mut(&session_key) else {
            return false;
        };
        let aw = annot.width.max(1);
        let ah = annot.height.max(1);
        let expected = (aw as usize) * (ah as usize) * 4;
        if annot.rgba.len() < expected {
            return false;
        }
        if res.annot_width != aw || res.annot_height != ah {
            res.tex_annot = create_annot_texture(device, aw, ah);
            res.annot_width = aw;
            res.annot_height = ah;
            res.last_annot_version = 0;
            res.bind_group = build_session_bind_group(
                device,
                &self.bind_group_layout,
                &self.sampler,
                &res.uniform_buf,
                &res.tex_y,
                &res.tex_uv,
                &res.tex_rgba,
                &res.tex_annot,
            );
        }
        if res.last_annot_version != annot.version {
            queue.write_texture(
                wgpu::TexelCopyTextureInfo {
                    texture: &res.tex_annot,
                    mip_level: 0,
                    origin: wgpu::Origin3d::ZERO,
                    aspect: wgpu::TextureAspect::All,
                },
                &annot.rgba[..expected],
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(aw * 4),
                    rows_per_image: Some(ah),
                },
                wgpu::Extent3d {
                    width: aw,
                    height: ah,
                    depth_or_array_layers: 1,
                },
            );
            res.last_annot_version = annot.version;
        }
        true
    }
}

fn create_annot_texture(device: &wgpu::Device, width: u32, height: u32) -> wgpu::Texture {
    device.create_texture(&wgpu::TextureDescriptor {
        label: Some("entangle-annot-plane"),
        size: wgpu::Extent3d {
            width: width.max(1),
            height: height.max(1),
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    })
}

#[allow(clippy::too_many_arguments)]
fn build_session_bind_group(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    sampler: &wgpu::Sampler,
    uniform_buf: &wgpu::Buffer,
    tex_y: &wgpu::Texture,
    tex_uv: &wgpu::Texture,
    tex_rgba: &wgpu::Texture,
    tex_annot: &wgpu::Texture,
) -> wgpu::BindGroup {
    let y_view = tex_y.create_view(&wgpu::TextureViewDescriptor::default());
    let uv_view = tex_uv.create_view(&wgpu::TextureViewDescriptor::default());
    let rgba_view = tex_rgba.create_view(&wgpu::TextureViewDescriptor::default());
    let annot_view = tex_annot.create_view(&wgpu::TextureViewDescriptor::default());

    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("entangle-video-bg"),
        layout,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: uniform_buf.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::TextureView(&y_view),
            },
            wgpu::BindGroupEntry {
                binding: 2,
                resource: wgpu::BindingResource::TextureView(&uv_view),
            },
            wgpu::BindGroupEntry {
                binding: 3,
                resource: wgpu::BindingResource::TextureView(&rgba_view),
            },
            wgpu::BindGroupEntry {
                binding: 4,
                resource: wgpu::BindingResource::Sampler(sampler),
            },
            wgpu::BindGroupEntry {
                binding: 5,
                resource: wgpu::BindingResource::TextureView(&annot_view),
            },
        ],
    })
}

/// Compute aspect-ratio-preserving scale factors `(scale_x, scale_y)` in `(0.0..=1.0]`.
pub fn compute_fit_scales(canvas_w: f32, canvas_h: f32, video_w: f32, video_h: f32) -> (f32, f32) {
    if canvas_w <= 1.0 || canvas_h <= 1.0 || video_w <= 1.0 || video_h <= 1.0 {
        return (1.0, 1.0);
    }
    let canvas_aspect = canvas_w / canvas_h;
    let video_aspect = video_w / video_h;
    if video_aspect > canvas_aspect {
        (1.0, canvas_aspect / video_aspect)
    } else {
        (video_aspect / canvas_aspect, 1.0)
    }
}

/// Iced shader primitive rendering one remote desktop frame (with optional annotation overlay).
#[derive(Debug)]
pub struct VideoFramePrimitive {
    pub session_key: u64,
    pub frame: Option<Arc<DecodedFrame>>,
    pub annotation: Option<Arc<AnnotationOverlayFrame>>,
    pub scale_mode: ViewScaleMode,
    pub pan: (f32, f32),
    pub sharpen_enabled: bool,
}

impl shader::Primitive for VideoFramePrimitive {
    type Pipeline = VideoCanvasPipeline;

    fn prepare(
        &self,
        pipeline: &mut Self::Pipeline,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        bounds: &Rectangle,
        viewport: &Viewport,
    ) {
        let Some(frame) = &self.frame else {
            let res = pipeline.ensure_session_resources(device, self.session_key, 2, 2, false);
            let uniforms = ShaderUniforms {
                scale_x: 1.0,
                scale_y: 1.0,
                offset_x: 0.0,
                offset_y: 0.0,
                tex_size: [2.0, 2.0],
                dst_size: [2.0, 2.0],
                uv_rect: [0.0, 0.0, 1.0, 1.0],
                mode: 2,
                filter_mode: 0,
                sharpen_strength: 0.0,
                has_annot: 0,
            };
            queue.write_buffer(&res.uniform_buf, 0, bytemuck::bytes_of(&uniforms));
            return;
        };

        let w = frame.width.max(2) & !1;
        let h = frame.height.max(2) & !1;
        let uv_full_res = matches!(frame.pixels, FramePixels::Yuv444 { .. });
        let res = pipeline.ensure_session_resources(device, self.session_key, w, h, uv_full_res);
        if res.last_frame_id != frame.frame_id {
            tracing::trace!(target: "entangle_video", display_id = frame.display_id,
                frame_id = frame.frame_id, "preparing remote frame for rendering");
        }

        let mode = match &frame.pixels {
            FramePixels::Nv12 { y, uv } => {
                if res.last_frame_id != frame.frame_id {
                    if y.len() >= (w * h) as usize {
                        queue.write_texture(
                            wgpu::TexelCopyTextureInfo {
                                texture: &res.tex_y,
                                mip_level: 0,
                                origin: wgpu::Origin3d::ZERO,
                                aspect: wgpu::TextureAspect::All,
                            },
                            &y[..(w * h) as usize],
                            wgpu::TexelCopyBufferLayout {
                                offset: 0,
                                bytes_per_row: Some(w),
                                rows_per_image: Some(h),
                            },
                            wgpu::Extent3d {
                                width: w,
                                height: h,
                                depth_or_array_layers: 1,
                            },
                        );
                    }
                    let uv_w = w / 2;
                    let uv_h = h / 2;
                    if uv.len() >= (w * uv_h) as usize {
                        queue.write_texture(
                            wgpu::TexelCopyTextureInfo {
                                texture: &res.tex_uv,
                                mip_level: 0,
                                origin: wgpu::Origin3d::ZERO,
                                aspect: wgpu::TextureAspect::All,
                            },
                            &uv[..(w * uv_h) as usize],
                            wgpu::TexelCopyBufferLayout {
                                offset: 0,
                                bytes_per_row: Some(w),
                                rows_per_image: Some(uv_h),
                            },
                            wgpu::Extent3d {
                                width: uv_w,
                                height: uv_h,
                                depth_or_array_layers: 1,
                            },
                        );
                    }
                    res.last_frame_id = frame.frame_id;
                }
                0u32
            }
            FramePixels::Yuv444 { y, uv } => {
                if res.last_frame_id != frame.frame_id {
                    if y.len() >= (w * h) as usize {
                        queue.write_texture(
                            wgpu::TexelCopyTextureInfo {
                                texture: &res.tex_y,
                                mip_level: 0,
                                origin: wgpu::Origin3d::ZERO,
                                aspect: wgpu::TextureAspect::All,
                            },
                            &y[..(w * h) as usize],
                            wgpu::TexelCopyBufferLayout {
                                offset: 0,
                                bytes_per_row: Some(w),
                                rows_per_image: Some(h),
                            },
                            wgpu::Extent3d {
                                width: w,
                                height: h,
                                depth_or_array_layers: 1,
                            },
                        );
                    }
                    if uv.len() >= (w * h * 2) as usize {
                        queue.write_texture(
                            wgpu::TexelCopyTextureInfo {
                                texture: &res.tex_uv,
                                mip_level: 0,
                                origin: wgpu::Origin3d::ZERO,
                                aspect: wgpu::TextureAspect::All,
                            },
                            &uv[..(w * h * 2) as usize],
                            wgpu::TexelCopyBufferLayout {
                                offset: 0,
                                bytes_per_row: Some(w * 2),
                                rows_per_image: Some(h),
                            },
                            wgpu::Extent3d {
                                width: w,
                                height: h,
                                depth_or_array_layers: 1,
                            },
                        );
                    }
                    res.last_frame_id = frame.frame_id;
                }
                3u32
            }
            FramePixels::Rgba(rgba) => {
                if res.last_frame_id != frame.frame_id && rgba.len() >= (w * h * 4) as usize {
                    queue.write_texture(
                        wgpu::TexelCopyTextureInfo {
                            texture: &res.tex_rgba,
                            mip_level: 0,
                            origin: wgpu::Origin3d::ZERO,
                            aspect: wgpu::TextureAspect::All,
                        },
                        &rgba[..(w * h * 4) as usize],
                        wgpu::TexelCopyBufferLayout {
                            offset: 0,
                            bytes_per_row: Some(w * 4),
                            rows_per_image: Some(h),
                        },
                        wgpu::Extent3d {
                            width: w,
                            height: h,
                            depth_or_array_layers: 1,
                        },
                    );
                    res.last_frame_id = frame.frame_id;
                }
                1u32
            }
        };

        let sf = viewport.scale_factor().max(0.5);
        let phys_canvas_w = (bounds.width * sf).round().max(1.0);
        let phys_canvas_h = (bounds.height * sf).round().max(1.0);

        let layout = compute_video_layout(
            phys_canvas_w,
            phys_canvas_h,
            w as f32,
            h as f32,
            self.scale_mode,
            self.pan,
        );

        // Select optimal resampling filter automatically based on source-to-destination ratio
        let vis_src_w = (layout.uv_rect[2] - layout.uv_rect[0]) * w as f32;
        let vis_src_h = (layout.uv_rect[3] - layout.uv_rect[1]) * h as f32;
        let is_exact_1to1 =
            (layout.dst_w - vis_src_w).abs() < 0.75 && (layout.dst_h - vis_src_h).abs() < 0.75;
        let min_ratio = (layout.dst_w / vis_src_w.max(1.0)).min(layout.dst_h / vis_src_h.max(1.0));

        let filter_mode = if is_exact_1to1 {
            0u32 // Direct 1:1 exact pixel sampling (zero blur)
        } else if min_ratio < 0.65 {
            2u32 // 4x4 supersampled anti-aliased downscaling
        } else {
            1u32 // 9-tap exact Catmull-Rom bicubic
        };

        // Apply stronger CAS when resampled or 4:2:0 compressed; keep subtle/off on lossless 1:1 RGBA
        let sharpen_strength = if !self.sharpen_enabled {
            0.0
        } else if is_exact_1to1 {
            if mode == 1 { 0.0 } else { 0.20 }
        } else {
            0.50
        };

        let has_annot = if let Some(annot) = &self.annotation {
            u32::from(pipeline.upload_annotation(device, queue, self.session_key, annot))
        } else {
            0
        };

        let uniforms = ShaderUniforms {
            scale_x: layout.ndc_scale.0,
            scale_y: layout.ndc_scale.1,
            offset_x: layout.ndc_offset.0,
            offset_y: layout.ndc_offset.1,
            tex_size: [w as f32, h as f32],
            dst_size: [layout.dst_w, layout.dst_h],
            uv_rect: layout.uv_rect,
            mode,
            filter_mode,
            sharpen_strength,
            has_annot,
        };
        if let Some(res) = pipeline.sessions.get(&self.session_key) {
            queue.write_buffer(&res.uniform_buf, 0, bytemuck::bytes_of(&uniforms));
        }
    }

    fn render(
        &self,
        pipeline: &Self::Pipeline,
        encoder: &mut wgpu::CommandEncoder,
        target: &wgpu::TextureView,
        clip_bounds: &Rectangle<u32>,
    ) {
        let Some(res) = pipeline.sessions.get(&self.session_key) else {
            return;
        };
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("entangle-video-pass"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: target,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Load,
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
        });

        pass.set_scissor_rect(
            clip_bounds.x,
            clip_bounds.y,
            clip_bounds.width,
            clip_bounds.height,
        );
        pass.set_viewport(
            clip_bounds.x as f32,
            clip_bounds.y as f32,
            clip_bounds.width as f32,
            clip_bounds.height as f32,
            0.0,
            1.0,
        );
        pass.set_pipeline(&pipeline.render_pipeline);
        pass.set_bind_group(0, &res.bind_group, &[]);
        pass.draw(0..6, 0..1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fit_mode_snaps_to_exact_integer_physical_pixels() {
        // 1920x1080 remote on 2560x1440 canvas (Retina logical 1280x720 @ 2x)
        let layout = compute_video_layout(2560.0, 1440.0, 1920.0, 1080.0, ViewScaleMode::Fit, (0.5, 0.5));
        assert_eq!(layout.dst_w.fract(), 0.0);
        assert_eq!(layout.dst_h.fract(), 0.0);
        assert_eq!(layout.pad_x.fract(), 0.0);
        assert_eq!(layout.pad_y.fract(), 0.0);
        assert_eq!((layout.dst_w, layout.dst_h), (2560.0, 1440.0));
    }

    #[test]
    fn original_1to1_mode_crops_and_pans_at_exact_texels() {
        // 3840x2160 remote inside 1920x1080 canvas -> visible UV span is exactly 0.5 x 0.5
        let centered = compute_video_layout(1920.0, 1080.0, 3840.0, 2160.0, ViewScaleMode::Original, (0.5, 0.5));
        assert_eq!((centered.dst_w, centered.dst_h), (1920.0, 1080.0));
        assert!((centered.uv_rect[0] - 0.25).abs() < 1e-5);
        assert!((centered.uv_rect[2] - 0.75).abs() < 1e-5);
        assert!((centered.uv_rect[1] - 0.25).abs() < 1e-5);
        assert!((centered.uv_rect[3] - 0.75).abs() < 1e-5);

        let top_left = compute_video_layout(1920.0, 1080.0, 3840.0, 2160.0, ViewScaleMode::Original, (0.0, 0.0));
        assert_eq!(top_left.uv_rect, [0.0, 0.0, 0.5, 0.5]);

        let bottom_right = compute_video_layout(1920.0, 1080.0, 3840.0, 2160.0, ViewScaleMode::Original, (1.0, 1.0));
        assert_eq!(bottom_right.uv_rect, [0.5, 0.5, 1.0, 1.0]);
    }
}
