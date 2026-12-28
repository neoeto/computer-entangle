struct Uniforms {
    // Aspect/pixel-aligned quad scale in NDC
    scale_x: f32,
    scale_y: f32,
    // Quad center offset in NDC (aligned to integer physical pixels)
    offset_x: f32,
    offset_y: f32,
    // Source texture dimensions in pixels
    tex_size: vec2<f32>,
    // Destination rendered video dimensions in physical pixels
    dst_size: vec2<f32>,
    // Visible source UV crop rectangle: (u_min, v_min, u_max, v_max)
    uv_rect: vec4<f32>,
    // 0 = NV12 (BT.709 4:2:0), 1 = RGBA (4:4:4), 2 = Waiting/Idle, 3 = YUV444 (BT.709 4:4:4)
    mode: u32,
    // 0 = direct 1:1 exact pixel, 1 = Catmull-Rom bicubic, 2 = 4x4 supersampled area downscale
    filter_mode: u32,
    // FidelityFX CAS adaptive sharpening strength (0.0 = off, typical 0.35..0.65)
    sharpen_strength: f32,
    // 1 when `tex_annot` contains active premultiplied-alpha screen annotations, 0 otherwise
    has_annot: u32,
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

@group(0) @binding(5)
var tex_annot: texture_2d<f32>;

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
    let base_uv = uvs[idx];
    var out: VertexOut;
    out.pos = vec4<f32>(p.x * u.scale_x + u.offset_x, p.y * u.scale_y + u.offset_y, 0.0, 1.0);
    out.uv = vec2<f32>(
        mix(u.uv_rect.x, u.uv_rect.z, base_uv.x),
        mix(u.uv_rect.y, u.uv_rect.w, base_uv.y),
    );
    return out;
}

fn yuv_to_srgb(y_raw: f32, uv_raw: vec2<f32>) -> vec3<f32> {
    // BT.709 limited-range YUV -> sRGB
    let y = max(0.0, (y_raw - 16.0 / 255.0) * (255.0 / 219.0));
    let cb = (uv_raw.r - 128.0 / 255.0) * (255.0 / 224.0);
    let cr = (uv_raw.g - 128.0 / 255.0) * (255.0 / 224.0);

    let r = y + 1.5748 * cr;
    let g = y - 0.1873 * cb - 0.4681 * cr;
    let b = y + 1.8556 * cb;
    return clamp(vec3<f32>(r, g, b), vec3<f32>(0.0), vec3<f32>(1.0));
}

fn sample_rgb(uv: vec2<f32>) -> vec3<f32> {
    let clamped = clamp(uv, vec2<f32>(0.0), vec2<f32>(1.0));
    if (u.mode == 0u || u.mode == 3u) {
        let y_raw = textureSampleLevel(tex_y, tex_sampler, clamped, 0.0).r;
        let uv_raw = textureSampleLevel(tex_uv, tex_sampler, clamped, 0.0).rg;
        return yuv_to_srgb(y_raw, uv_raw);
    }
    return textureSampleLevel(tex_rgba, tex_sampler, clamped, 0.0).rgb;
}

// Exact 4x4 Catmull-Rom bicubic evaluated with 9 hardware-bilinear taps.
// Preserves sharp desktop UI text edges far better than plain bilinear scaling.
fn sample_catmull_rom(uv: vec2<f32>) -> vec3<f32> {
    let tex_pos = uv * u.tex_size;
    let tex_pos1 = floor(tex_pos - 0.5) + 0.5;
    let f = tex_pos - tex_pos1;
    let f2 = f * f;
    let f3 = f2 * f;

    let w0 = -0.5 * f3 + f2 - 0.5 * f;
    let w1 = 1.5 * f3 - 2.5 * f2 + vec2<f32>(1.0);
    let w2 = -1.5 * f3 + 2.0 * f2 + 0.5 * f;
    let w3 = 0.5 * f3 - 0.5 * f2;

    let w12 = w1 + w2;
    let offset12 = w2 / max(w12, vec2<f32>(1e-5));

    let inv_size = vec2<f32>(1.0) / u.tex_size;
    let tc0 = (tex_pos1 - vec2<f32>(1.0)) * inv_size;
    let tc12 = (tex_pos1 + offset12) * inv_size;
    let tc3 = (tex_pos1 + vec2<f32>(2.0)) * inv_size;

    var sum = vec3<f32>(0.0);
    sum += sample_rgb(vec2<f32>(tc0.x,  tc0.y))  * (w0.x  * w0.y);
    sum += sample_rgb(vec2<f32>(tc12.x, tc0.y))  * (w12.x * w0.y);
    sum += sample_rgb(vec2<f32>(tc3.x,  tc0.y))  * (w3.x  * w0.y);

    sum += sample_rgb(vec2<f32>(tc0.x,  tc12.y)) * (w0.x  * w12.y);
    sum += sample_rgb(vec2<f32>(tc12.x, tc12.y)) * (w12.x * w12.y);
    sum += sample_rgb(vec2<f32>(tc3.x,  tc12.y)) * (w3.x  * w12.y);

    sum += sample_rgb(vec2<f32>(tc0.x,  tc3.y))  * (w0.x  * w3.y);
    sum += sample_rgb(vec2<f32>(tc12.x, tc3.y))  * (w12.x * w3.y);
    sum += sample_rgb(vec2<f32>(tc3.x,  tc3.y))  * (w3.x  * w3.y);

    return clamp(sum, vec3<f32>(0.0), vec3<f32>(1.0));
}

// 4x4 tent-weighted supersampling across the exact destination pixel footprint.
// Prevents 1px stroke drop-out and shimmer when shrinking 4K/5K displays to smaller windows.
fn sample_supersample_downscale(uv: vec2<f32>) -> vec3<f32> {
    let uv_span = u.uv_rect.zw - u.uv_rect.xy;
    let footprint = uv_span / max(u.dst_size, vec2<f32>(1.0));

    var offsets = array<f32, 4>(-0.375, -0.125, 0.125, 0.375);
    var weights = array<f32, 4>(0.18, 0.32, 0.32, 0.18);

    var sum = vec3<f32>(0.0);
    for (var j = 0; j < 4; j = j + 1) {
        let wy = weights[j];
        let dy = offsets[j] * footprint.y;
        for (var i = 0; i < 4; i = i + 1) {
            let w = weights[i] * wy;
            let dx = offsets[i] * footprint.x;
            sum += sample_rgb(uv + vec2<f32>(dx, dy)) * w;
        }
    }
    return clamp(sum, vec3<f32>(0.0), vec3<f32>(1.0));
}

fn sample_filtered(uv: vec2<f32>) -> vec3<f32> {
    if (u.filter_mode == 1u) {
        return sample_catmull_rom(uv);
    }
    if (u.filter_mode == 2u) {
        return sample_supersample_downscale(uv);
    }
    return sample_rgb(uv);
}

// Contrast Adaptive Sharpening (FidelityFX CAS-inspired): restores crisp text edges
// after resampling or video compression while suppressing ringing halos on high-contrast lines.
fn apply_cas(c: vec3<f32>, uv: vec2<f32>) -> vec3<f32> {
    let uv_span = u.uv_rect.zw - u.uv_rect.xy;
    let step_dst = uv_span / max(u.dst_size, vec2<f32>(1.0));
    let step_tex = vec2<f32>(1.0) / max(u.tex_size, vec2<f32>(1.0));
    let step_uv = max(step_dst, step_tex);

    let n = sample_rgb(uv + vec2<f32>(0.0, -step_uv.y));
    let s = sample_rgb(uv + vec2<f32>(0.0,  step_uv.y));
    let e = sample_rgb(uv + vec2<f32>( step_uv.x, 0.0));
    let w = sample_rgb(uv + vec2<f32>(-step_uv.x, 0.0));

    let mn = min(min(min(n, s), min(e, w)), c);
    let mx = max(max(max(n, s), max(e, w)), c);

    let inv_mx = vec3<f32>(1.0) / max(mx, vec3<f32>(1e-4));
    let amp = clamp(min(mn, vec3<f32>(1.0) - mx) * inv_mx, vec3<f32>(0.0), vec3<f32>(1.0));
    let peak = -mix(0.05, 0.19, clamp(u.sharpen_strength, 0.0, 1.0));
    let weight = sqrt(amp) * peak;

    let sharpened = (c + (n + s + e + w) * weight) / (vec3<f32>(1.0) + 4.0 * weight);
    return clamp(sharpened, vec3<f32>(0.0), vec3<f32>(1.0));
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

    var rgb_srgb = sample_filtered(in.uv);
    if (u.sharpen_strength > 0.001) {
        rgb_srgb = apply_cas(rgb_srgb, in.uv);
    }

    if (u.has_annot != 0u) {
        let annot = textureSampleLevel(tex_annot, tex_sampler, clamp(in.uv, vec2<f32>(0.0), vec2<f32>(1.0)), 0.0);
        rgb_srgb = clamp(annot.rgb + rgb_srgb * (1.0 - annot.a), vec3<f32>(0.0), vec3<f32>(1.0));
    }

    // Iced's wgpu render target is sRGB on standard surfaces, so convert sRGB -> linear
    // when writing from an unorm texture so colors match the host desktop faithfully.
    let linear = srgb_to_linear(rgb_srgb);
    return vec4<f32>(linear, 1.0);
}
