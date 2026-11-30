// Dual-Kawase backdrop blur (Bjørge, "Bandwidth-efficient rendering", SIGGRAPH 2015): 5-tap downsample, 8-tap tent
// upsample, each pass a fullscreen triangle into an Rgba16Float pyramid level. The pyramid holds linear light;
// `flags` decode the first pass's input and encode the last pass's output when the endpoints are not linear.
struct Pass {
    texel: vec2<f32>, // 1 / source size
    offset: f32,      // tap distance in source texels
    flags: u32,       // 1: decode sRGB on input, 2: encode sRGB on output
}
@group(0) @binding(0) var<uniform> p: Pass;
@group(0) @binding(1) var src: texture_2d<f32>;
@group(0) @binding(2) var samp: sampler;

struct Out {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
}

@vertex
fn vs(@builtin(vertex_index) vi: u32) -> Out {
    let uv = vec2<f32>(f32((vi << 1u) & 2u), f32(vi & 2u));
    var o: Out;
    o.pos = vec4<f32>(uv.x * 2.0 - 1.0, 1.0 - uv.y * 2.0, 0.0, 1.0);
    o.uv = uv;
    return o;
}

fn to_linear(c: vec3<f32>) -> vec3<f32> {
    let x = clamp(c, vec3<f32>(0.0), vec3<f32>(1.0));
    return select(pow((x + 0.055) / 1.055, vec3<f32>(2.4)), x / 12.92, x <= vec3<f32>(0.04045));
}

fn to_srgb(c: vec3<f32>) -> vec3<f32> {
    let x = clamp(c, vec3<f32>(0.0), vec3<f32>(1.0));
    return select(1.055 * pow(x, vec3<f32>(1.0 / 2.4)) - 0.055, x * 12.92, x <= vec3<f32>(0.0031308));
}

// Explicit LOD: no derivatives, so no uniformity requirement on the caller.
fn tap(uv: vec2<f32>) -> vec3<f32> {
    let c = textureSampleLevel(src, samp, uv, 0.0).rgb;
    if ((p.flags & 1u) != 0u) {
        return to_linear(c);
    }
    return c;
}

fn emit(c: vec3<f32>) -> vec4<f32> {
    if ((p.flags & 2u) != 0u) {
        return vec4<f32>(to_srgb(c), 1.0);
    }
    return vec4<f32>(c, 1.0);
}

@fragment
fn down(i: Out) -> @location(0) vec4<f32> {
    let d = p.texel * p.offset;
    var s = tap(i.uv) * 4.0;
    s += tap(i.uv - d);
    s += tap(i.uv + d);
    s += tap(i.uv + vec2<f32>(d.x, -d.y));
    s += tap(i.uv + vec2<f32>(-d.x, d.y));
    return emit(s * 0.125);
}

@fragment
fn up(i: Out) -> @location(0) vec4<f32> {
    let d = p.texel * p.offset;
    var s = tap(i.uv + vec2<f32>(-2.0 * d.x, 0.0));
    s += tap(i.uv + vec2<f32>(2.0 * d.x, 0.0));
    s += tap(i.uv + vec2<f32>(0.0, -2.0 * d.y));
    s += tap(i.uv + vec2<f32>(0.0, 2.0 * d.y));
    s += tap(i.uv + vec2<f32>(-d.x, -d.y)) * 2.0;
    s += tap(i.uv + vec2<f32>(d.x, -d.y)) * 2.0;
    s += tap(i.uv + vec2<f32>(-d.x, d.y)) * 2.0;
    s += tap(i.uv + vec2<f32>(d.x, d.y)) * 2.0;
    return emit(s / 12.0);
}
