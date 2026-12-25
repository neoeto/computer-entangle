struct Uniforms {
    // Aspect-ratio fit scale in NDC: (video_w / canvas_w, video_h / canvas_h)
    scale_x: f32,
    scale_y: f32,
    // 0 = NV12 (BT.709), 1 = RGBA, 2 = Waiting/Idle
    mode: u32,
    _pad: u32,
};

@group(0) @binding(0)
var<uniform> u: Uniforms;

@group(0) @binding(1)
var tex_y: texture_2d<f32>;

@group(0) @binding(2)
var tex_uv: texture_2d<f32>;

@group(0) @binding(3)
var tex_rgba: texture_2d<f32>;

@group(0) @binding(4)
var tex_sampler: sampler;

struct VertexOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) idx: u32) -> VertexOut {
    var positions = array<vec2<f32>, 6>(
        vec2<f32>(-1.0, -1.0),
        vec2<f32>( 1.0, -1.0),
        vec2<f32>( 1.0,  1.0),
        vec2<f32>(-1.0, -1.0),
        vec2<f32>( 1.0,  1.0),
        vec2<f32>(-1.0,  1.0),
    );
    var uvs = array<vec2<f32>, 6>(
        vec2<f32>(0.0, 1.0),
        vec2<f32>(1.0, 1.0),
        vec2<f32>(1.0, 0.0),
        vec2<f32>(0.0, 1.0),
        vec2<f32>(1.0, 0.0),
        vec2<f32>(0.0, 0.0),
    );

    let p = positions[idx];
    var out: VertexOut;
    out.pos = vec4<f32>(p.x * u.scale_x, p.y * u.scale_y, 0.0, 1.0);
    out.uv = uvs[idx];
    return out;
}

fn srgb_to_linear(c: vec3<f32>) -> vec3<f32> {
    let low = c / 12.92;
    let high = pow((c + 0.055) / 1.055, vec3<f32>(2.4));
    return select(high, low, c <= vec3<f32>(0.04045));
}

@fragment
fn fs_main(in: VertexOut) -> @location(0) vec4<f32> {
    if (u.mode == 2u) {
        // Subtle dark slate waiting surface
        return vec4<f32>(0.02, 0.025, 0.035, 1.0);
    }

    var rgb_srgb: vec3<f32>;
    if (u.mode == 0u) {
        // NV12 BT.709 limited-range YUV -> sRGB
        let y_raw = textureSample(tex_y, tex_sampler, in.uv).r;
        let uv_raw = textureSample(tex_uv, tex_sampler, in.uv).rg;

        let y = max(0.0, (y_raw - 16.0 / 255.0) * (255.0 / 219.0));
        let cb = (uv_raw.r - 128.0 / 255.0) * (255.0 / 224.0);
        let cr = (uv_raw.g - 128.0 / 255.0) * (255.0 / 224.0);

        let r = y + 1.5748 * cr;
        let g = y - 0.1873 * cb - 0.4681 * cr;
        let b = y + 1.8556 * cb;
        rgb_srgb = clamp(vec3<f32>(r, g, b), vec3<f32>(0.0), vec3<f32>(1.0));
    } else {
        rgb_srgb = textureSample(tex_rgba, tex_sampler, in.uv).rgb;
    }

    // Iced's wgpu render target is sRGB on standard surfaces, so convert sRGB -> linear
    // when writing from an unorm texture so colors match the host desktop faithfully.
    let linear = srgb_to_linear(rgb_srgb);
    return vec4<f32>(linear, 1.0);
}
