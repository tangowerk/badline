// Presents the VIC-II index framebuffer: crop, PAL aspect (done by the viewport),
// sharp scaling (nearest with a one-output-pixel smooth edge) and frame blending.

struct Uniforms {
    // Crop in framebuffer texels: x, y, w, h.
    crop: vec4<f32>,
    // Picture rectangle in output pixels: x, y, w, h.
    view: vec4<f32>,
    // x = blend weight of tex_b, y/z = output pixels per texel (edge sharpness).
    params: vec4<f32>,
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
    let size = vec2<i32>(u.crop.zw);
    let c = clamp(p, vec2<i32>(0), size - vec2<i32>(1)) + vec2<i32>(u.crop.xy);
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

@fragment
fn fs(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let q = (pos.xy - u.view.xy) / u.view.zw;
    if (any(q < vec2<f32>(0.0)) || any(q >= vec2<f32>(1.0))) {
        return vec4<f32>(0.0, 0.0, 0.0, 1.0);
    }
    let uv = q * u.crop.zw;
    let a = sharp(tex_a, uv);
    let b = sharp(tex_b, uv);
    return vec4<f32>(mix(a.rgb, b.rgb, u.params.x), 1.0);
}
