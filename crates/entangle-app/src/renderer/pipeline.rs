use std::collections::HashMap;
use std::sync::Arc;

use bytemuck::{Pod, Zeroable};
use entangle_media::{DecodedFrame, FramePixels};
use iced::widget::shader::{self, Viewport};
use iced::{Rectangle, wgpu};

#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable)]
struct ShaderUniforms {
    scale_x: f32,
    scale_y: f32,
    mode: u32,
    _pad: u32,
}

struct SessionGpuResources {
    width: u32,
    height: u32,
    last_frame_id: u64,
    tex_y: wgpu::Texture,
    tex_uv: wgpu::Texture,
    tex_rgba: wgpu::Texture,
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
    ) -> &mut SessionGpuResources {
        let w = width.max(2) & !1;
        let h = height.max(2) & !1;

        let needs_create = match self.sessions.get(&session_key) {
            Some(res) => res.width != w || res.height != h,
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

            let tex_uv = device.create_texture(&wgpu::TextureDescriptor {
                label: Some("entangle-uv-plane"),
                size: wgpu::Extent3d {
                    width: (w / 2).max(1),
                    height: (h / 2).max(1),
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

            let uniform_buf = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("entangle-video-uniforms"),
                size: std::mem::size_of::<ShaderUniforms>() as u64,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });

            let y_view = tex_y.create_view(&wgpu::TextureViewDescriptor::default());
            let uv_view = tex_uv.create_view(&wgpu::TextureViewDescriptor::default());
            let rgba_view = tex_rgba.create_view(&wgpu::TextureViewDescriptor::default());

            let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("entangle-video-bg"),
                layout: &self.bind_group_layout,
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
                        resource: wgpu::BindingResource::Sampler(&self.sampler),
                    },
                ],
            });

            self.sessions.insert(
                session_key,
                SessionGpuResources {
                    width: w,
                    height: h,
                    last_frame_id: 0,
                    tex_y,
                    tex_uv,
                    tex_rgba,
                    uniform_buf,
                    bind_group,
                },
            );
        }

        self.sessions.get_mut(&session_key).unwrap()
    }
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

/// Iced shader primitive rendering one remote desktop frame.
#[derive(Debug)]
pub struct VideoFramePrimitive {
    pub session_key: u64,
    pub frame: Option<Arc<DecodedFrame>>,
    pub stretch_fill: bool,
}

impl shader::Primitive for VideoFramePrimitive {
    type Pipeline = VideoCanvasPipeline;

    fn prepare(
        &self,
        pipeline: &mut Self::Pipeline,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        bounds: &Rectangle,
        _viewport: &Viewport,
    ) {
        let Some(frame) = &self.frame else {
            let res = pipeline.ensure_session_resources(device, self.session_key, 2, 2);
            let uniforms = ShaderUniforms {
                scale_x: 1.0,
                scale_y: 1.0,
                mode: 2,
                _pad: 0,
            };
            queue.write_buffer(&res.uniform_buf, 0, bytemuck::bytes_of(&uniforms));
            return;
        };

        let w = frame.width.max(2) & !1;
        let h = frame.height.max(2) & !1;
        let res = pipeline.ensure_session_resources(device, self.session_key, w, h);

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

        let (scale_x, scale_y) = if self.stretch_fill {
            (1.0, 1.0)
        } else {
            compute_fit_scales(bounds.width, bounds.height, w as f32, h as f32)
        };

        let uniforms = ShaderUniforms {
            scale_x,
            scale_y,
            mode,
            _pad: 0,
        };
        queue.write_buffer(&res.uniform_buf, 0, bytemuck::bytes_of(&uniforms));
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
