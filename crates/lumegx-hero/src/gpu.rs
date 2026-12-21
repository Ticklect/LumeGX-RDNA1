//! Optional wgpu path: one paint callback that draws the art with per-pixel warps.

use std::collections::HashMap;

use egui::{Pos2, Rect};
use egui_wgpu::wgpu;
use egui_wgpu::wgpu::util::DeviceExt as _;

use crate::assets::{HeroAssets, Rgba};
use crate::hero::Placement;
use crate::motion::MotionTuning;

/// Must match the egui renderer's own settings, or wgpu rejects the pipeline.
/// eframe: `msaa_samples` = `NativeOptions::multisampling` (min 1),
/// `depth_format` = Some(..) only if you set `NativeOptions::depth_buffer`.
#[derive(Clone, Copy, Debug)]
pub struct GpuOptions {
    pub msaa_samples: u32,
    pub depth_format: Option<wgpu::TextureFormat>,
}

impl Default for GpuOptions {
    fn default() -> Self {
        Self { msaa_samples: 1, depth_format: None }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, bytemuck::Pod, bytemuck::Zeroable)]
struct Uniforms {
    screen_art: [f32; 4],
    place: [f32; 4],
    quad: [f32; 4],
    amp: [f32; 4],
    heat: [f32; 4],
    exhaust: [f32; 4],
}

struct SceneRes {
    uniforms: wgpu::Buffer,
    bind_group: wgpu::BindGroup,
}

/// Lives in egui-wgpu's `callback_resources`.
struct HeroGpu {
    pipeline: wgpu::RenderPipeline,
    scenes: HashMap<u64, SceneRes>,
}

fn upload(device: &wgpu::Device, queue: &wgpu::Queue, label: &str, img: &Rgba, mips: bool) -> wgpu::Texture {
    let levels = if mips { (img.width.max(img.height) as f32).log2().floor() as u32 + 1 } else { 1 };
    let size = wgpu::Extent3d { width: img.width as u32, height: img.height as u32, depth_or_array_layers: 1 };
    let tex = device.create_texture(&wgpu::TextureDescriptor {
        label: Some(label),
        size,
        mip_level_count: levels,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        // the art is gamma-encoded and the shader outputs gamma, like egui's own textures
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    let mut level = image::RgbaImage::from_raw(img.width as u32, img.height as u32, img.pixels.clone()).expect("rgba size");
    for mip in 0..levels {
        let (w, h) = level.dimensions();
        queue.write_texture(
            wgpu::TexelCopyTextureInfo { texture: &tex, mip_level: mip, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
            level.as_raw(),
            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(4 * w), rows_per_image: Some(h) },
            wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        );
        if mip + 1 < levels {
            level = image::imageops::resize(&level, (w / 2).max(1), (h / 2).max(1), image::imageops::FilterType::Triangle);
        }
    }
    tex
}

/// Upload the art for one scene and (once) build the pipeline.
pub(crate) fn install(rs: &egui_wgpu::RenderState, assets: &HeroAssets, id: u64, opts: GpuOptions) -> Result<(), String> {
    let device = &rs.device;
    let mut renderer = rs.renderer.write();
    let res = &mut renderer.callback_resources;

    if !res.contains::<HeroGpu>() {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("lumegx_hero"),
            source: wgpu::ShaderSource::Wgsl(include_str!("hero.wgsl").into()),
        });
        let layout = bind_group_layout(device);
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("lumegx_hero"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let entry = if rs.target_format.is_srgb() { "fs_linear" } else { "fs_gamma" };
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("lumegx_hero"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                buffers: &[],
                compilation_options: wgpu::PipelineCompilationOptions::default(),
            },
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: opts.depth_format.map(|format| wgpu::DepthStencilState {
                format,
                depth_write_enabled: Some(false),
                depth_compare: Some(wgpu::CompareFunction::Always),
                stencil: wgpu::StencilState::default(),
                bias: wgpu::DepthBiasState::default(),
            }),
            multisample: wgpu::MultisampleState { count: opts.msaa_samples.max(1), mask: !0, alpha_to_coverage_enabled: false },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some(entry),
                targets: &[Some(wgpu::ColorTargetState {
                    format: rs.target_format,
                    blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
                compilation_options: wgpu::PipelineCompilationOptions::default(),
            }),
            multiview_mask: None,
            cache: None,
        });
        res.insert(HeroGpu { pipeline, scenes: HashMap::new() });
    }

    let layout = bind_group_layout(device);
    let art = upload(device, &rs.queue, "lumegx_hero_art", &assets.base, true);
    let motion = upload(device, &rs.queue, "lumegx_hero_motion", &assets.motion_map(), false);
    let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
        label: Some("lumegx_hero"),
        address_mode_u: wgpu::AddressMode::ClampToEdge,
        address_mode_v: wgpu::AddressMode::ClampToEdge,
        address_mode_w: wgpu::AddressMode::ClampToEdge,
        mag_filter: wgpu::FilterMode::Linear,
        min_filter: wgpu::FilterMode::Linear,
        mipmap_filter: wgpu::MipmapFilterMode::Linear,
        ..Default::default()
    });
    let uniforms = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
        label: Some("lumegx_hero_uniforms"),
        contents: bytemuck::bytes_of(&Uniforms::default()),
        usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
    });
    let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("lumegx_hero"),
        layout: &layout,
        entries: &[
            wgpu::BindGroupEntry { binding: 0, resource: uniforms.as_entire_binding() },
            wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&art.create_view(&Default::default())) },
            wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::TextureView(&motion.create_view(&Default::default())) },
            wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::Sampler(&sampler) },
        ],
    });
    res.get_mut::<HeroGpu>().ok_or("missing hero pipeline")?.scenes.insert(id, SceneRes { uniforms, bind_group });
    Ok(())
}

fn bind_group_layout(device: &wgpu::Device) -> wgpu::BindGroupLayout {
    let tex = |binding| wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::FRAGMENT,
        ty: wgpu::BindingType::Texture {
            multisampled: false,
            sample_type: wgpu::TextureSampleType::Float { filterable: true },
            view_dimension: wgpu::TextureViewDimension::D2,
        },
        count: None,
    };
    device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("lumegx_hero"),
        entries: &[
            wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX | wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None },
                count: None,
            },
            tex(1),
            tex(2),
            wgpu::BindGroupLayoutEntry {
                binding: 3,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                count: None,
            },
        ],
    })
}

/// One frame's draw of one scene.
pub(crate) struct HeroCallback {
    id: u64,
    u: Uniforms,
}

impl HeroCallback {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(id: u64, assets: &HeroAssets, pl: Placement, rect: Rect, clip: Rect, t: f32, k: f32, tu: &MotionTuning) -> Self {
        let size = assets.size();
        let art = Rect::from_min_size(pl.origin, size * pl.scale);
        let quad = rect.intersect(art).intersect(clip);
        let quad = if quad.is_positive() { quad } else { Rect::from_min_max(Pos2::ZERO, Pos2::ZERO) };
        let ex = &assets.manifest.exhaust;
        let e = |i: usize| ex.get(i).copied().unwrap_or([0.0, 0.0]);
        Self {
            id,
            u: Uniforms {
                screen_art: [0.0, 0.0, size.x, size.y], // screen size is filled in at prepare time
                place: [pl.origin.x, pl.origin.y, pl.scale, t],
                quad: [quad.min.x, quad.min.y, quad.max.x, quad.max.y],
                amp: [
                    tu.palms * k * assets.palms.is_some() as u8 as f32,
                    tu.clouds * k,
                    tu.water * k,
                    tu.road * k,
                ],
                heat: [tu.heat * k, ex.len().min(2) as f32, 1.0, 0.0],
                exhaust: [e(0)[0], e(0)[1], e(1)[0], e(1)[1]],
            },
        }
    }
}

impl egui_wgpu::CallbackTrait for HeroCallback {
    fn prepare(
        &self,
        _device: &wgpu::Device,
        queue: &wgpu::Queue,
        screen: &egui_wgpu::ScreenDescriptor,
        _encoder: &mut wgpu::CommandEncoder,
        res: &mut egui_wgpu::CallbackResources,
    ) -> Vec<wgpu::CommandBuffer> {
        if let Some(scene) = res.get::<HeroGpu>().and_then(|g| g.scenes.get(&self.id)) {
            let mut u = self.u;
            u.screen_art[0] = screen.size_in_pixels[0] as f32 / screen.pixels_per_point;
            u.screen_art[1] = screen.size_in_pixels[1] as f32 / screen.pixels_per_point;
            u.heat[2] = screen.pixels_per_point;
            queue.write_buffer(&scene.uniforms, 0, bytemuck::bytes_of(&u));
        }
        Vec::new()
    }

    fn paint(&self, info: egui::PaintCallbackInfo, pass: &mut wgpu::RenderPass<'static>, res: &egui_wgpu::CallbackResources) {
        let Some(gpu) = res.get::<HeroGpu>() else { return };
        let Some(scene) = gpu.scenes.get(&self.id) else { return };
        if self.u.quad[2] <= self.u.quad[0] || self.u.quad[3] <= self.u.quad[1] {
            return;
        }
        // draw in whole-screen coordinates; egui has already set the scissor to the clip rect
        let [w, h] = info.screen_size_px;
        pass.set_viewport(0.0, 0.0, w as f32, h as f32, 0.0, 1.0);
        pass.set_pipeline(&gpu.pipeline);
        pass.set_bind_group(0, &scene.bind_group, &[]);
        pass.draw(0..6, 0..1);
    }
}
