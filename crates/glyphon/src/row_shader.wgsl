struct VertexInput {
    @builtin(vertex_index) vertex_idx: u32,
    @location(0) pos: vec2<i32>,
    @location(1) dim: u32,
    @location(2) uv: u32,
    @location(3) color: u32,
    @location(4) content_type_with_srgb: u32,
    @location(5) depth: f32,
    // Termurion patch 8: the row this glyph belongs to.
    @location(6) row_id: u32,
}

struct VertexOutput {
    @invariant @builtin(position) position: vec4<f32>,
    @location(0) color: vec4<f32>,
    @location(1) uv: vec2<f32>,
    @location(2) @interpolate(flat) content_type: u32,
    // Termurion patch 11: 1 when a color glyph's linear color must go to Display P3 in fs_main.
    @location(3) @interpolate(flat) out_p3: u32,
};

struct Params {
    screen_resolution: vec2<u32>,
    // Termurion patch 11: the display's peak over SDR white, and bit 0 = the target is Display P3.
    headroom: f32,
    flags: u32,
};

@group(0) @binding(0)
var color_atlas_texture: texture_2d<f32>;

@group(0) @binding(1)
var mask_atlas_texture: texture_2d<f32>;

@group(0) @binding(2)
var atlas_sampler: sampler;

@group(1) @binding(0)
var<uniform> params: Params;

// Termurion patch 6: one entry per row.
struct RowUniform {
    offset: vec2<i32>,
    // Termurion patch 11: the boost for this row's GLYPH_HDR glyphs, and bit 0 = ROW_P3_ENCODED.
    gain: f32,
    flags: u32,
    // min x, min y, max x, max y: the row's bounds clamped to the viewport.
    clip: vec4<i32>,
};

// Termurion patch 8: 512 rows (16384 bytes, the GLES 3.0 uniform block limit); a dynamic offset
// picks the chunk an id falls in.
struct RowTable {
    rows: array<RowUniform, 512>,
};

@group(2) @binding(0)
var<uniform> table: RowTable;

fn srgb_to_linear(c: f32) -> f32 {
    if c <= 0.04045 {
        return c / 12.92;
    } else {
        return pow((c + 0.055) / 1.055, 2.4);
    }
}

// Termurion patch 11: the rows of `import::p3_to_srgb` (linear Display P3 to linear sRGB) and
// of `import::srgb_to_p3` (the inverse).
fn p3_to_srgb(c: vec3<f32>) -> vec3<f32> {
    return vec3<f32>(
        1.2249401 * c.x - 0.2249404 * c.y,
        -0.0420569 * c.x + 1.0420571 * c.y,
        -0.0196376 * c.x - 0.0786361 * c.y + 1.0982735 * c.z,
    );
}

fn srgb_to_p3(c: vec3<f32>) -> vec3<f32> {
    return vec3<f32>(
        0.822462 * c.x + 0.177538 * c.y,
        0.0331942 * c.x + 0.9668057 * c.y,
        0.0170827 * c.x + 0.0723975 * c.y + 0.91052 * c.z,
    );
}

// The twin of `hdr::boost`: scales linear color by gain, but never past headroom at the
// brightest channel, so the hue holds. Negative components count as 0.
fn boost(rgb: vec3<f32>, gain: f32, headroom: f32) -> vec3<f32> {
    if !(gain > 1.0) {
        return rgb;
    }
    let c = max(rgb, vec3<f32>(0.0));
    let peak = max(c.x, max(c.y, c.z));
    var g = gain;
    if peak > 0.0 {
        g = min(gain, max(max(headroom, 1.0) / peak, 1.0));
    }
    return c * g;
}

// vs_main with the row offset and prepare_glyph's CPU clipping, in the same integer steps.
@vertex
fn vs_row(in_vert: VertexInput) -> VertexOutput {
    let row = table.rows[in_vert.row_id % 512u];
    var x = in_vert.pos.x + row.offset.x;
    var y = in_vert.pos.y + row.offset.y;
    var width = i32(in_vert.dim & 0xffffu);
    var height = i32((in_vert.dim & 0xffff0000u) >> 16u);
    let color = in_vert.color;
    var uv = vec2<u32>(in_vert.uv & 0xffffu, (in_vert.uv & 0xffff0000u) >> 16u);
    let clip = row.clip;

    let max_x = x + width;
    let max_y = y + height;
    // The CPU drops these glyphs; a zero-size quad draws nothing.
    // Termurion patch 8: dim 0 is a slot's padding; no real glyph is prepared with zero size.
    let culled = in_vert.dim == 0u || x > clip.z || max_x < clip.x || y > clip.w || max_y < clip.y;

    if x < clip.x {
        uv.x = uv.x + u32(clip.x - x);
        x = clip.x;
        width = max_x - clip.x;
    }
    if x + width > clip.z {
        width = clip.z - x;
    }
    if y < clip.y {
        uv.y = uv.y + u32(clip.y - y);
        y = clip.y;
        height = max_y - clip.y;
    }
    if y + height > clip.w {
        height = clip.w - y;
    }
    if culled {
        width = 0;
        height = 0;
    }

    var pos = vec2<i32>(x, y);

    let corner_position = vec2<u32>(
        in_vert.vertex_idx & 1u,
        (in_vert.vertex_idx >> 1u) & 1u,
    );

    let corner_offset = vec2<u32>(u32(width), u32(height)) * corner_position;

    uv = uv + corner_offset;
    pos = pos + vec2<i32>(corner_offset);

    var vert_output: VertexOutput;

    vert_output.position = vec4<f32>(
        2.0 * vec2<f32>(pos) / vec2<f32>(params.screen_resolution) - 1.0,
        in_vert.depth,
        1.0,
    );

    vert_output.position.y *= -1.0;

    // Termurion patch 11: bit 15 of the low half marks a mask glyph for the boost.
    let content_type = in_vert.content_type_with_srgb & 0x7fffu;
    let glyph_hdr = (in_vert.content_type_with_srgb & 0x8000u) != 0u;
    let srgb = (in_vert.content_type_with_srgb & 0xffff0000u) >> 16u;

    switch srgb {
        case 0u: {
            vert_output.color = vec4<f32>(
                f32((color & 0x00ff0000u) >> 16u) / 255.0,
                f32((color & 0x0000ff00u) >> 8u) / 255.0,
                f32(color & 0x000000ffu) / 255.0,
                f32((color & 0xff000000u) >> 24u) / 255.0,
            );
        }
        case 1u: {
            vert_output.color = vec4<f32>(
                srgb_to_linear(f32((color & 0x00ff0000u) >> 16u) / 255.0),
                srgb_to_linear(f32((color & 0x0000ff00u) >> 8u) / 255.0),
                srgb_to_linear(f32(color & 0x000000ffu) / 255.0),
                f32((color & 0xff000000u) >> 24u) / 255.0,
            );
        }
        default: {}
    }

    // Termurion patch 11: P3 decode, boost and P3 encode, in linear light only (the Web color
    // mode leaves colors alone). With nothing set, no color changes.
    vert_output.out_p3 = 0u;
    if srgb == 1u {
        let to_p3 = (params.flags & 1u) != 0u;
        if content_type == 1u {
            var rgb = vert_output.color.rgb;
            if (row.flags & 1u) != 0u {
                rgb = p3_to_srgb(rgb);
            }
            if glyph_hdr {
                rgb = boost(rgb, row.gain, params.headroom);
            }
            if to_p3 {
                rgb = srgb_to_p3(rgb);
            }
            vert_output.color = vec4<f32>(rgb, vert_output.color.a);
        } else if to_p3 {
            vert_output.out_p3 = 1u;
        }
    }

    var dim: vec2<u32> = vec2(0u);
    switch content_type {
        case 0u: {
            dim = textureDimensions(color_atlas_texture);
            break;
        }
        case 1u: {
            dim = textureDimensions(mask_atlas_texture);
            break;
        }
        default: {}
    }

    vert_output.content_type = content_type;

    vert_output.uv = vec2<f32>(uv) / vec2<f32>(dim);

    return vert_output;
}

@fragment
fn fs_main(in_frag: VertexOutput) -> @location(0) vec4<f32> {
    switch in_frag.content_type {
        case 0u: {
            let texel = textureSampleLevel(color_atlas_texture, atlas_sampler, in_frag.uv, 0.0);
            if in_frag.out_p3 != 0u {
                return vec4<f32>(srgb_to_p3(texel.rgb), texel.a);
            }
            return texel;
        }
        case 1u: {
            return vec4<f32>(in_frag.color.rgb, in_frag.color.a * textureSampleLevel(mask_atlas_texture, atlas_sampler, in_frag.uv, 0.0).x);
        }
        default: {
            return vec4<f32>(0.0);
        }
    }
}
