// Presents the VIC-II index framebuffer: crop, PAL aspect (done by the viewport),
// sharp scaling (nearest with a one-output-pixel smooth edge), frame blending and
// black frame insertion / rolling scan (see `timing/bfi.rs`). With a CRT look
// (`crt.rs`) the picture goes through `crt_fs` instead of the sharp scaler.

struct Uniforms {
    // Crop in framebuffer texels: x, y, w, h.
    crop: vec4<f32>,
    // Picture rectangle in output pixels: x, y, w, h.
    view: vec4<f32>,
    // x = blend weight of tex_b, y/z = output pixels per texel (edge sharpness),
    // w = 1 when the interlace blender marks colours to mix (high nibble).
    params: vec4<f32>,
    // BFI: x = mode (0 off, 1 lit refresh, 2 rolling scan), y = phase, z = k,
    // w = lit refreshes per frame.
    bfi: vec4<f32>,
    // x = light gain, y = scan edge ramp (refreshes), z = 1 if colours are
    // sRGB-encoded (gain must be applied in linear light).
    bfi2: vec4<f32>,
    // CRT look: x = scanline strength, y/z = beam width dark/bright (lines),
    // w = glow.
    crt: vec4<f32>,
    // x/y = luma/chroma blur (pixels), z = mask (0 none, 1 aperture, 2 slot,
    // 3 dots), w = mask strength.
    crt2: vec4<f32>,
    // x = curvature, y = vignette, z = corner radius (share of the height),
    // w = 1 when the CRT path is on.
    crt3: vec4<f32>,
    // CRT effects (#29): x = power-on progress (1 = done), y = degauss strength,
    // z = seconds since the degauss started.
    fx: vec4<f32>,
    // Layer effects (#24): per group (border, background, foreground, sprites)
    // x = brightness, y = saturation, w = 1 when on.
    layers: array<vec4<f32>, 4>,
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
    let v = textureLoad(t, c, 0).r;
    return layer_fx(colour(v), v >> 8u);
}

fn colour(v: u32) -> vec4<f32> {
    let a = u.palette[v & 15u];
    let m = (v >> 4u) & 15u;
    if (u.params.w < 0.5 || m == (v & 15u)) {
        return a;
    }
    // Interlace blender: the eye's average of the two flickering colours.
    let b = u.palette[m];
    if (u.bfi2.z > 0.5) {
        return vec4<f32>(to_srgb(0.5 * (to_linear(a.rgb) + to_linear(b.rgb))), 1.0);
    }
    return 0.5 * (a + b);
}

// Layer effects (#24): brightness and saturation of the pixel's layer group
// (1 = border … 4 = sprites, 0 = no layer map), in linear light.
fn layer_fx(c: vec4<f32>, g: u32) -> vec4<f32> {
    if (g == 0u || g > 4u || u.layers[0].w < 0.5) {
        return c;
    }
    let k = u.layers[g - 1u];
    var l = c.rgb;
    if (u.bfi2.z > 0.5) {
        l = to_linear(l);
    }
    let y = dot(l, vec3<f32>(0.2126, 0.7152, 0.0722));
    l = max(mix(vec3<f32>(y), l, k.y) * k.x, vec3<f32>(0.0));
    let top = max(l.r, max(l.g, l.b));
    if (top > 1.0) {
        l = l / top;
    }
    if (u.bfi2.z > 0.5) {
        l = to_srgb(l);
    }
    return vec4<f32>(l, c.a);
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

// ---------------------------------------------------------------- CRT

// Video signal (gamma-encoded) of a texel.
fn signal(t: texture_2d<u32>, p: vec2<i32>) -> vec3<f32> {
    let c = texel(t, p).rgb;
    if (u.bfi2.z > 0.5) {
        return c;
    }
    return to_srgb(c);
}

fn gauss(d: f32, s: f32) -> f32 {
    let x = d / s;
    return exp(-0.5 * x * x);
}

// One line at horizontal position x (texels), filtered like the video path:
// luma and chroma with their own bandwidth; returns linear light.
fn crt_row(t: texture_2d<u32>, x: f32, r: i32) -> vec3<f32> {
    let c = x - 0.5;
    let x0 = i32(floor(c));
    let k = vec3<f32>(0.299, 0.587, 0.114);
    var ya = 0.0;
    var wy = 0.0;
    var ca = vec3<f32>(0.0);
    var wc = 0.0;
    for (var j = -2; j <= 3; j++) {
        let p = x0 + j;
        let d = c - f32(p);
        let s = signal(t, vec2<i32>(p, r));
        let l = dot(s, k);
        let a = gauss(d, u.crt2.x);
        let b = gauss(d, u.crt2.y);
        ya += l * a;
        wy += a;
        ca += (s - vec3<f32>(l)) * b;
        wc += b;
    }
    let s = clamp(vec3<f32>(ya / wy) + ca / wc, vec3<f32>(0.0), vec3<f32>(1.0));
    return to_linear(s);
}

// The beams of the lines around uv (texels): linear light.
fn crt_beam(t: texture_2d<u32>, uv: vec2<f32>) -> vec3<f32> {
    let y = uv.y - 0.5;
    let i = i32(floor(y));
    let f = y - f32(i);
    // Integrate over the output pixel: widen the beam by its height.
    let aa = 0.4 / max(u.params.z, 0.5);
    // Scanlines need room: fade them out below ~3 output pixels per line.
    let scan = u.crt.x * smoothstep(2.0, 3.5, u.params.z);
    var acc = vec3<f32>(0.0);
    var sum = vec3<f32>(0.0);
    var near = vec3<f32>(0.0);
    for (var k = -1; k <= 2; k++) {
        let l = crt_row(t, uv.x, i + k);
        let d = f - f32(k);
        let s = sqrt(pow(mix(vec3<f32>(u.crt.y), vec3<f32>(u.crt.z), l), vec3<f32>(2.0)) + vec3<f32>(aa * aa));
        let x = vec3<f32>(d) / s;
        acc += l * exp(-0.5 * x * x) / (s * 2.5066283);
        sum += l;
        if ((k == 0 && f < 0.5) || (k == 1 && f >= 0.5)) {
            near = l;
        }
    }
    let c = mix(near, acc, scan);
    return c + u.crt.w * sum * 0.25;
}

fn crt_mask(pos: vec2<f32>) -> vec3<f32> {
    let kind = u.crt2.z;
    if (kind < 0.5 || u.crt2.w <= 0.0) {
        return vec3<f32>(1.0);
    }
    // Triads of 3 output pixels (6 on very large pictures).
    let s = max(1.0, round(u.view.z / 2400.0));
    let px = floor(pos / s);
    var idx = px.x;
    var dark = 1.0;
    if (kind > 2.5) {
        // Dots: every row shifted by one sub-pixel.
        idx = px.x + px.y;
    } else if (kind > 1.5) {
        // Slots: 3 × 4 cells, neighbour columns staggered by half a cell.
        let col = floor(px.x / 3.0);
        let row = (px.y + 2.0 * (col % 2.0)) % 4.0;
        if (row < 1.0) {
            dark = 0.5;
        }
    }
    let i = i32(idx % 3.0);
    var m = vec3<f32>(0.0);
    m[i] = 3.0 * dark;
    // Mean 1 (lost light comes back as brighter sub-pixels; the clip below
    // softens the brightest).
    return mix(vec3<f32>(1.0), m, u.crt2.w);
}

fn crt_out(l: vec3<f32>) -> vec4<f32> {
    var c = l;
    let m = max(c.r, max(c.g, c.b));
    if (m > 1.0) {
        c = c / m;
    }
    if (u.bfi2.z > 0.5) {
        return vec4<f32>(to_srgb(c), 1.0);
    }
    return vec4<f32>(c, 1.0);
}

fn crt_fs(pos: vec2<f32>) -> vec4<f32> {
    let q = (pos - u.view.xy) / u.view.zw;
    // Barrel curvature, scaled so the edge centres stay at the edges.
    let a = u.view.z / u.view.w;
    let c = q - vec2<f32>(0.5);
    let d = c * vec2<f32>(a, 1.0);
    let k = u.crt3.x;
    let r2 = dot(d, d);
    let w = c * (1.0 + k * r2) / vec2<f32>(1.0 + k * 0.25 * a * a, 1.0 + k * 0.25) + vec2<f32>(0.5);
    // Rounded corners, one output pixel of antialiasing at the edge.
    let e = (vec2<f32>(0.5) - abs(w - vec2<f32>(0.5))) * u.view.zw;
    let rad = u.crt3.z * u.view.w;
    let o = max(vec2<f32>(rad) - e, vec2<f32>(0.0));
    let inside = min(min(e.x, e.y), rad - length(o));
    let alpha = clamp(inside + 0.5, 0.0, 1.0);
    if (alpha <= 0.0) {
        return vec4<f32>(0.0, 0.0, 0.0, 1.0);
    }
    // Power-on: a bright line opens up into the picture.
    let p = u.fx.x;
    var ws = w;
    var gain = 1.0;
    var line = 0.0;
    if (p < 1.0) {
        let sy = max(smoothstep(0.12, 0.7, p), 0.002);
        let sx = smoothstep(0.0, 0.15, p);
        ws = vec2<f32>(0.5) + (w - vec2<f32>(0.5)) / vec2<f32>(max(sx, 0.002), sy);
        gain = 1.0 + 2.0 * (1.0 - smoothstep(0.1, 0.8, p));
        let dy = (w.y - 0.5) / max(sy * 0.5, 0.004);
        line = exp(-dy * dy) * (1.0 - smoothstep(0.1, 0.35, p)) * step(abs(w.x - 0.5), sx * 0.5) * 3.0;
    }
    // Degauss: the picture wobbles and its colours swim while the coil dies down.
    let dg = u.fx.y;
    var tint = vec3<f32>(1.0);
    if (dg > 0.0) {
        let t = u.fx.z;
        ws += dg * vec2<f32>(
            0.010 * sin(ws.y * 23.0 + t * 37.0) + 0.004 * sin(ws.y * 7.0 - t * 61.0),
            0.006 * sin(ws.x * 17.0 + t * 29.0)
        );
        let ph = t * 9.0 + ws.y * 6.0 + ws.x * 4.0;
        tint = vec3<f32>(1.0) + dg * 0.7 * vec3<f32>(sin(ph), sin(ph + 2.094), sin(ph + 4.189));
    }
    let uv = ws * u.crop.zw + fract(u.crop.xy);
    var l: vec3<f32>;
    if (u.bfi.x < 0.5) {
        if (u.params.x <= 0.0) {
            l = crt_beam(tex_a, uv);
        } else if (u.params.x >= 1.0) {
            l = crt_beam(tex_b, uv);
        } else {
            l = mix(crt_beam(tex_a, uv), crt_beam(tex_b, uv), u.params.x);
        }
    } else if (u.bfi.x < 1.5) {
        l = crt_beam(tex_b, uv) * u.bfi2.x;
    } else {
        let sw = scan_weights(q.y);
        l = (crt_beam(tex_b, uv) * sw.x + crt_beam(tex_a, uv) * sw.y) * u.bfi2.x;
    }
    if (p < 1.0 && (any(ws < vec2<f32>(0.0)) || any(ws > vec2<f32>(1.0)))) {
        l = vec3<f32>(0.0);
    }
    l = max(l * gain * tint, vec3<f32>(0.0)) + vec3<f32>(line);
    let v = 1.0 - u.crt3.y * r2 * 2.0;
    return crt_out(l * crt_mask(pos) * v * alpha);
}

@fragment
fn fs(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    if (u.crt3.w > 0.5) {
        return crt_fs(pos.xy);
    }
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
