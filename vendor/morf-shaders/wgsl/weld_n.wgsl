// MUI N-shape analytic material welding from an Rgba32Float data texture.
// Uniform ABI: 3 vec4<f32>, 48 bytes, all offsets multiples of 16.
// Data texture (`sources`): Rgba32Float, width = 6 texels per source, height = N rows (1..=64).
//   col 0: geom   = (center.x, center.y, half_size.x, half_size.y) in domain-local units
//   col 1: params = (radius, border_width, cos(angle), sin(angle))
//   col 2: fill0  = (L, a, b, alpha) Oklab + straight alpha
//   col 3: fill1  = (L, a, b, alpha) Oklab + straight alpha
//   col 4: edge   = (L, a, b, alpha) Oklab + straight alpha
//   col 5: grad   = (start.x, start.y, proj.x, proj.y) in source-local coordinates
//
// WebGL2 / GLSL ES 3.00 / HLSL SM 5.0 / MSL 2.3 / SPIR-V 1.3 safe:
// - Uniform-only buffer + textureLoad on texture_2d<f32> (no storage buffers).
// - Uniformly evaluated L2 gradient derivatives (dpdx/dpdy) before any divergent return.

struct WeldNParams {
    viewport: vec4<f32>, // texture size.xy, logical domain size.xy
    cfg: vec4<f32>,      // reach, material blend, morph, source count
    policy: vec4<f32>,   // fill policy (0=Blend,1=Keep,2=Omit), border policy, reserved, fixed AA
}

@group(0) @binding(0) var<uniform> u: WeldNParams;
@group(0) @binding(1) var sources: texture_2d<f32>;

const MAX_WELD_N_SOURCES: u32 = 64u;

struct Vertex {
    @builtin(position) position: vec4<f32>,
    @location(0) point: vec2<f32>,
}

@vertex fn vs_main(@builtin(vertex_index) i: u32) -> Vertex {
    let corners = array<vec2<f32>, 6>(
        vec2<f32>(0.0, 0.0), vec2<f32>(1.0, 0.0), vec2<f32>(0.0, 1.0),
        vec2<f32>(0.0, 1.0), vec2<f32>(1.0, 0.0), vec2<f32>(1.0, 1.0),
    );
    let p = corners[i] * u.viewport.zw;
    var o: Vertex;
    o.position = vec4<f32>(
        p.x / u.viewport.z * 2.0 - 1.0,
        1.0 - p.y / u.viewport.w * 2.0,
        0.0,
        1.0,
    );
    o.point = p;
    return o;
}

fn load_texel(col: i32, row: i32) -> vec4<f32> {
    return textureLoad(sources, vec2<i32>(col, row), 0);
}

fn local_point(geom: vec4<f32>, params: vec4<f32>, p: vec2<f32>) -> vec2<f32> {
    let q = p - geom.xy;
    return vec2<f32>(
        params.z * q.x + params.w * q.y,
        -params.w * q.x + params.z * q.y,
    );
}

fn rect_distance(geom: vec4<f32>, params: vec4<f32>, p: vec2<f32>) -> f32 {
    let r = min(params.x, min(geom.z, geom.w));
    let q = abs(local_point(geom, params, p)) - geom.zw + vec2<f32>(r);
    return length(max(q, vec2<f32>(0.0))) + min(max(q.x, q.y), 0.0) - r;
}

// C2-continuous cubic polynomial smooth minimum.
fn smin_cubic(a: f32, b: f32, k: f32) -> f32 {
    if k <= 1e-6 {
        return min(a, b);
    }
    let h = max(k - abs(a - b), 0.0) / k;
    return min(a, b) - h * h * h * k * (1.0 / 6.0);
}

fn gradient_lab(
    geom: vec4<f32>,
    params: vec4<f32>,
    fill0: vec4<f32>,
    fill1: vec4<f32>,
    grad: vec4<f32>,
    p: vec2<f32>,
) -> vec4<f32> {
    let t = clamp(dot(local_point(geom, params, p) - grad.xy, grad.zw), 0.0, 1.0);
    let a = mix(fill0.a, fill1.a, t);
    let lab = mix(fill0.rgb * fill0.a, fill1.rgb * fill1.a, t) / max(a, 1e-12);
    return vec4<f32>(lab, a);
}

fn lab_linear(v: vec4<f32>) -> vec4<f32> {
    var lms = vec3<f32>(
        v.x + 0.3963377774 * v.y + 0.2158037573 * v.z,
        v.x - 0.1055613458 * v.y - 0.0638541728 * v.z,
        v.x - 0.0894841775 * v.y - 1.2914855480 * v.z,
    );
    lms = lms * lms * lms;
    return vec4<f32>(
        4.0767416621 * lms.x - 3.3077115913 * lms.y + 0.2309699292 * lms.z,
        -1.2684380046 * lms.x + 2.6097574011 * lms.y - 0.3413193965 * lms.z,
        -0.0041960863 * lms.x - 0.7034186147 * lms.y + 1.7076147010 * lms.z,
        v.a,
    );
}

fn premul(c: vec4<f32>) -> vec4<f32> {
    return vec4<f32>(c.rgb * c.a, c.a);
}

fn over(a: vec4<f32>, b: vec4<f32>) -> vec4<f32> {
    return a + b * (1.0 - a.a);
}

fn coverage(d: f32, aa: f32) -> f32 {
    return clamp(0.5 - d / aa, 0.0, 1.0);
}

fn encode_srgb(c0: vec3<f32>) -> vec3<f32> {
    let c = clamp(c0, vec3<f32>(0.0), vec3<f32>(1.0));
    return select(
        1.055 * pow(c, vec3<f32>(1.0 / 2.4)) - vec3<f32>(0.055),
        12.92 * c,
        c <= vec3<f32>(0.0031308),
    );
}

// Returns LINEAR premultiplied RGBA. Host sRGB encoding happens only in fs_hybrid.
fn shade(p: vec2<f32>) -> vec4<f32> {
    let n = min(u32(u.cfg.w), MAX_WELD_N_SOURCES);
    let t = u.cfg.z * u.cfg.z * (3.0 - 2.0 * u.cfg.z);
    let k_geo = 2.0 * u.cfg.x * t;

    // Pass 1 (uniform control flow): evaluate hard minimum and cubic smooth-min SDF.
    var d = 1e6;
    var hard_min = 1e6;
    for (var i: u32 = 0u; i < MAX_WELD_N_SOURCES; i = i + 1u) {
        if i >= n {
            break;
        }
        let row = i32(i);
        let geom = load_texel(0, row);
        let params = load_texel(1, row);
        let di = rect_distance(geom, params, p);
        hard_min = min(hard_min, di);
        if i == 0u {
            d = di;
        } else {
            d = smin_cubic(d, di, k_geo);
        }
    }

    // L2 screen-space gradient AA evaluated unconditionally before any divergent return.
    let derivative = length(vec2<f32>(dpdx(d), dpdy(d)));
    let pixel = max(u.viewport.z / u.viewport.x, u.viewport.w / u.viewport.y);
    let aa = select(max(derivative, pixel), u.policy.w, u.policy.w > 0.0);
    let a = coverage(d, aa);
    if a <= 0.0 || n == 0u {
        return vec4<f32>(0.0);
    }

    // Pass 2: accumulate original layers and compact-support cubic Oklab material weights.
    let k_mat = u.cfg.y * t;
    var original = vec4<f32>(0.0);
    var old_fill = vec4<f32>(0.0);
    var fill_lab_acc = vec3<f32>(0.0);
    var fill_alpha_acc = 0.0;
    var border_lab_acc = vec3<f32>(0.0);
    var border_alpha_acc = 0.0;
    var border_width_acc = 0.0;
    var weight_sum = 0.0;

    for (var i: u32 = 0u; i < MAX_WELD_N_SOURCES; i = i + 1u) {
        if i >= n {
            break;
        }
        let row = i32(i);
        let geom = load_texel(0, row);
        let params = load_texel(1, row);
        let fill0 = load_texel(2, row);
        let fill1 = load_texel(3, row);
        let edge = load_texel(4, row);
        let grad = load_texel(5, row);
        let di = rect_distance(geom, params, p);

        let lab_fill = select(
            gradient_lab(geom, params, fill0, fill1, grad, p),
            vec4<f32>(0.0),
            u.policy.x == 2.0,
        );
        let lab_border = select(edge, vec4<f32>(0.0), u.policy.y == 2.0);

        let sa = coverage(di, aa);
        let ring = max(0.0, sa - coverage(di + params.y, aa));
        let f = premul(lab_linear(lab_fill));
        let b = premul(lab_linear(lab_border));
        original = over(over(b * (ring / max(sa, 1e-12)), f) * sa, original);
        old_fill = over(f * sa, old_fill);

        var wi = 0.0;
        if k_mat <= 1e-6 {
            wi = select(0.0, 1.0, di <= hard_min + 1e-6);
        } else {
            let h = clamp(1.0 - (di - hard_min) / k_mat, 0.0, 1.0);
            wi = h * h * h;
        }
        weight_sum = weight_sum + wi;
        fill_lab_acc = fill_lab_acc + lab_fill.rgb * lab_fill.a * wi;
        fill_alpha_acc = fill_alpha_acc + lab_fill.a * wi;
        border_lab_acc = border_lab_acc + lab_border.rgb * lab_border.a * wi;
        border_alpha_acc = border_alpha_acc + lab_border.a * wi;
        border_width_acc = border_width_acc + params.y * wi;
    }

    var result = original;
    if t > 0.0 {
        let inv_w = 1.0 / max(weight_sum, 1e-12);
        result = vec4<f32>(0.0);
        if u.policy.x == 0.0 {
            let alpha = fill_alpha_acc * inv_w;
            let lab = fill_lab_acc / max(fill_alpha_acc, 1e-12);
            result = premul(lab_linear(vec4<f32>(lab, alpha))) * a;
        } else if u.policy.x == 1.0 {
            result = old_fill;
        }

        if u.policy.y == 0.0 {
            let width = border_width_acc * inv_w;
            let b_alpha = border_alpha_acc * inv_w;
            let b_lab = border_lab_acc / max(border_alpha_acc, 1e-12);
            let b = lab_linear(vec4<f32>(b_lab, b_alpha));
            let ring = max(0.0, a - coverage(d + width, aa));
            result = result * (1.0 - b.a * ring / max(a, 1e-12)) + premul(b) * ring;
        } else if u.policy.y == 1.0 {
            for (var i: u32 = 0u; i < MAX_WELD_N_SOURCES; i = i + 1u) {
                if i >= n {
                    break;
                }
                let row = i32(i);
                let geom = load_texel(0, row);
                let params = load_texel(1, row);
                let edge = load_texel(4, row);
                let di = rect_distance(geom, params, p);
                let b = lab_linear(edge);
                let ring = max(0.0, coverage(di, aa) - coverage(di + params.y, aa));
                let ratio = min(1.0, ring / max(a, 1e-12));
                result = result * (1.0 - b.a * ratio) + premul(b) * ring;
            }
        }

        let base = coverage(hard_min, aa);
        let added = clamp((a - base) / max(a, 1e-12), 0.0, 1.0);
        result = mix(original, result, t + (1.0 - t) * added);
    }

    return result;
}

// Rgba8Unorm, sRGB-encoded, premultiplied: matches weld.wgsl fs_hybrid output contract.
@fragment fn fs_hybrid(vertex: Vertex) -> @location(0) vec4<f32> {
    let c = shade(vertex.point);
    return vec4<f32>(encode_srgb(c.rgb / max(c.a, 1e-12)) * c.a, c.a);
}
