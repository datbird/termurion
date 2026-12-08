struct Screen {
    size: vec2<f32>,
    // Termurion patch 11 (glyphon): a whole number, bit 0 = the target is Display P3.
    flags: f32,
    unused: f32,
};

// The rows of `import::srgb_to_p3`: linear sRGB to linear Display P3.
fn srgb_to_p3(c: vec3<f32>) -> vec3<f32> {
    return vec3<f32>(
        0.822462 * c.x + 0.177538 * c.y,
        0.0331942 * c.x + 0.9668057 * c.y,
        0.0170827 * c.x + 0.0723975 * c.y + 0.91052 * c.z,
    );
}

@group(0) @binding(0) var<uniform> screen: Screen;
@group(1) @binding(0) var picture: texture_2d<f32>;
@group(1) @binding(1) var picture_sampler: sampler;

struct In {
    @location(0) pos: vec2<f32>,
    @location(1) uv: vec2<f32>,
};

struct Out {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
    @location(1) @interpolate(flat) to_p3: u32,
};

@vertex
fn vs(v: In) -> Out {
    var o: Out;
    let p = v.pos / screen.size * 2.0 - 1.0;
    o.pos = vec4<f32>(p.x, -p.y, 0.0, 1.0);
    o.uv = v.uv;
    o.to_p3 = u32(screen.flags) & 1u;
    return o;
}

@fragment
fn fs(i: Out) -> @location(0) vec4<f32> {
    let texel = textureSample(picture, picture_sampler, i.uv);
    if i.to_p3 != 0u {
        return vec4<f32>(srgb_to_p3(texel.rgb), texel.a);
    }
    return texel;
}
