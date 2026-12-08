struct Screen {
    size: vec2<f32>,
    // Termurion patch 11 (glyphon): a whole number, bit 0 = the target is Display P3, bit 1 =
    // quad colors are extended sRGB encoded (the float target's form) rather than linear.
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

// The twin of `hdr::ext_decode`: the sRGB transfer, sign preserving and open above 1.
fn ext_decode(c: f32) -> f32 {
    let a = abs(c);
    var l: f32;
    if a <= 0.04045 {
        l = a / 12.92;
    } else {
        l = pow((a + 0.055) / 1.055, 2.4);
    }
    return select(l, -l, c < 0.0);
}

@group(0) @binding(0) var<uniform> screen: Screen;

struct In {
    @location(0) pos: vec2<f32>,
    @location(1) color: vec4<f32>,
};

struct Out {
    @builtin(position) pos: vec4<f32>,
    @location(0) color: vec4<f32>,
};

@vertex
fn vs(v: In) -> Out {
    var o: Out;
    let p = v.pos / screen.size * 2.0 - 1.0;
    o.pos = vec4<f32>(p.x, -p.y, 0.0, 1.0);
    var rgb = v.color.rgb;
    let flags = u32(screen.flags);
    if (flags & 2u) != 0u {
        rgb = vec3<f32>(ext_decode(rgb.x), ext_decode(rgb.y), ext_decode(rgb.z));
    }
    if (flags & 1u) != 0u {
        rgb = srgb_to_p3(rgb);
    }
    o.color = vec4<f32>(rgb, v.color.a);
    return o;
}

@fragment
fn fs(i: Out) -> @location(0) vec4<f32> {
    return i.color;
}
