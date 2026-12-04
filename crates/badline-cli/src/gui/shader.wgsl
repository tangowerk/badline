// Presents the VIC-II index framebuffer: crop, PAL aspect (done by the viewport),
// sharp scaling (nearest with a one-output-pixel smooth edge), frame blending and
// black frame insertion / rolling scan (see `timing/bfi.rs`).

struct Uniforms {
    // Crop in framebuffer texels: x, y, w, h.
    crop: vec4<f32>,
    // Picture rectangle in output pixels: x, y, w, h.
    view: vec4<f32>,
    // x = blend weight of tex_b, y/z = output pixels per texel (edge sharpness).
    params: vec4<f32>,
    // BFI: x = mode (0 off, 1 lit refresh, 2 rolling scan), y = phase, z = k,
    // w = lit refreshes per frame.
    bfi: vec4<f32>,
    // x = light gain, y = scan edge ramp (refreshes), z = 1 if colours are
    // sRGB-encoded (gain must be applied in linear light).
    bfi2: vec4<f32>,
    palette: array<vec4<f32>, 16>,
}

@group(0) @binding(0) var<uniform> u: Uniforms;
@group(0) @binding(1) var tex_a: texture_2d<u32>;
@group(0) @binding(2) var tex_b: texture_2d<u32>;

@vertex
fn vs(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
    // One triangle covering the screen.
    let x = f32((i << 1u) & 2u);
    let y = f32(i & 2u);
    return vec4<f32>(x * 2.0 - 1.0, 1.0 - y * 2.0, 0.0, 1.0);
}

fn texel(t: texture_2d<u32>, p: vec2<i32>) -> vec4<f32> {
    // The crop origin may be fractional (smart crop easing): `p` counts from its
    // whole-pixel floor.
    let o = vec2<i32>(floor(u.crop.xy));
    let size = vec2<i32>(ceil(u.crop.xy + u.crop.zw)) - o;
    let c = clamp(p, vec2<i32>(0), size - vec2<i32>(1)) + o;
    return u.palette[textureLoad(t, c, 0).r & 15u];
}

// Bilinear between the four nearest texels with the weights squeezed to a one
// output pixel wide transition: sharp at any scale, no uneven pixel widths.
fn sharp(t: texture_2d<u32>, uv: vec2<f32>) -> vec4<f32> {
    let p = uv - vec2<f32>(0.5);
    let i = floor(p);
    let f = p - i;
    let g = clamp((f - vec2<f32>(0.5)) * u.params.yz + vec2<f32>(0.5), vec2<f32>(0.0), vec2<f32>(1.0));
    let ii = vec2<i32>(i);
    let top = mix(texel(t, ii), texel(t, ii + vec2<i32>(1, 0)), g.x);
    let bottom = mix(texel(t, ii + vec2<i32>(0, 1)), texel(t, ii + vec2<i32>(1, 1)), g.x);
    return mix(top, bottom, g.y);
}

fn ramp(s: f32, edge: f32) -> f32 {
    return clamp((s - edge) / u.bfi2.y + 0.5, 0.0, 1.0);
}

// Rolling scan weights of picture row y (0..1): (current frame, previous frame).
fn scan_weights(y: f32) -> vec2<f32> {
    let s = y * u.bfi.z;
    let a = u.bfi.y - u.bfi.w + 1.0;
    let b = u.bfi.y + 1.0;
    let t = s - u.bfi.z;
    // Hard top edge at the picture's first row (a ramp would need the next frame).
    let top = select(ramp(s, a), 1.0, a == 0.0);
    return vec2<f32>(top - ramp(s, b), ramp(t, a) - ramp(t, b));
}

fn to_linear(c: vec3<f32>) -> vec3<f32> {
    return select(pow((c + vec3<f32>(0.055)) / 1.055, vec3<f32>(2.4)), c / 12.92, c <= vec3<f32>(0.04045));
}

fn to_srgb(c: vec3<f32>) -> vec3<f32> {
    return select(1.055 * pow(c, vec3<f32>(1.0 / 2.4)) - vec3<f32>(0.055), c * 12.92, c <= vec3<f32>(0.0031308));
}

// Light gain with a hue-preserving clip (a channel above 1 scales all down).
fn boost(c: vec3<f32>) -> vec3<f32> {
    var l = c;
    if (u.bfi2.z > 0.5) {
        l = to_linear(c);
    }
    l = l * u.bfi2.x;
    let m = max(l.r, max(l.g, l.b));
    if (m > 1.0) {
        l = l / m;
    }
    if (u.bfi2.z > 0.5) {
        return to_srgb(l);
    }
    return l;
}

@fragment
fn fs(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let q = (pos.xy - u.view.xy) / u.view.zw;
    if (any(q < vec2<f32>(0.0)) || any(q >= vec2<f32>(1.0))) {
        return vec4<f32>(0.0, 0.0, 0.0, 1.0);
    }
    let uv = q * u.crop.zw + fract(u.crop.xy);
    let a = sharp(tex_a, uv);
    let b = sharp(tex_b, uv);
    if (u.bfi.x < 0.5) {
        return vec4<f32>(mix(a.rgb, b.rgb, u.params.x), 1.0);
    }
    if (u.bfi.x < 1.5) {
        return vec4<f32>(boost(b.rgb), 1.0);
    }
    // Rolling scan: tex_b = this frame, tex_a = the previous one. Weights stay
    // in linear light (a ramp is a time share of the refresh).
    let w = scan_weights(q.y);
    var na = a.rgb;
    var nb = b.rgb;
    if (u.bfi2.z > 0.5) {
        na = to_linear(na);
        nb = to_linear(nb);
    }
    var l = nb * w.x + na * w.y;
    if (u.bfi2.z > 0.5) {
        l = to_srgb(l);
    }
    return vec4<f32>(boost(l), 1.0);
}
