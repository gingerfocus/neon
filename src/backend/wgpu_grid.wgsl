struct Glyph {
    x0: u32,
    y0: u32,
    width: u32,
    height: u32,
    x_offset: i32,
    y_offset: i32,
};

struct Uniforms {
    width_px: u32,
    height_px: u32,
    x_tiles: u32,
    y_tiles: u32,
    glyph_height: u32,
    glyph_advance: u32,
    cursor_col: u32,
    cursor_row: u32,
    cursor_shape: u32, // 0 = block, 1 = vertical bar, 2 = horizontal underline, 3 = none
    _pad0: u32,
    _pad1: u32,
    _pad2: u32,
    glyphs: array<Glyph, 256>,
};

struct Cell {
    glyph: u32,
    fg: u32,
    bg: u32,
    flags: u32,
};

@group(0) @binding(0) var font_tex: texture_2d<f32>;
@group(0) @binding(1) var<storage, read> u: Uniforms;
@group(0) @binding(2) var<storage, read> cells: array<Cell>;

struct VsOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) v_tex_coords: vec2<f32>,
    @location(1) v_cell_coords: vec2<f32>,
    @location(2) @interpolate(flat) v_glyph: u32,
    @location(3) @interpolate(flat) v_fg: u32,
    @location(4) @interpolate(flat) v_bg: u32,
    @location(5) @interpolate(flat) v_is_cursor: u32,
};

fn vertex_position(i: u32) -> vec2<i32> {
    switch (i % 6u) {
        case 0u: { return vec2<i32>(0, 0); }
        case 1u: { return vec2<i32>(1, 0); }
        case 2u: { return vec2<i32>(0, 1); }
        case 3u: { return vec2<i32>(1, 0); }
        case 4u: { return vec2<i32>(0, 1); }
        default: { return vec2<i32>(1, 1); }
    }
}

@vertex
fn vs_main(@builtin(vertex_index) vertex_index: u32) -> VsOut {
    var out: VsOut;

    let tile_id = vertex_index / 6u;
    let x_tiles = max(u.x_tiles, 1u);
    let y_tiles = max(u.y_tiles, 1u);

    let cell = cells[tile_id];
    out.v_glyph = min(cell.glyph, 255u);
    out.v_fg = cell.fg;
    out.v_bg = cell.bg;

    let tile_x = tile_id % x_tiles;
    let tile_y = tile_id / x_tiles;
    out.v_is_cursor = select(0u, 1u, tile_x == u.cursor_col && tile_y == u.cursor_row && u.cursor_shape < 3u);

    let glyph = u.glyphs[out.v_glyph];

    let tile = vec2<i32>(i32(tile_x), i32(y_tiles - 1u - tile_y));
    let p = vertex_position(vertex_index);

    var tile_pos_px = (tile + p) * vec2<i32>(i32(u.glyph_advance), i32(u.glyph_height));

    let x_padding = u.width_px - (u.glyph_advance * x_tiles);
    var dx: f32 = 0.0;
    if (x_padding > 0u && tile_x == x_tiles - 1u && p.x == 1) {
        dx = f32(x_padding);
        tile_pos_px.x += i32(x_padding);
    }

    let y_padding = u.height_px - (u.glyph_height * y_tiles);
    var dy: f32 = 0.0;
    if (y_padding > 0u) {
        if (tile_y == 0u && p.y == 1) {
            tile_pos_px.y += i32(y_padding);
            dy = f32(y_padding) / 2.0;
        } else if (tile_y == y_tiles - 1u && p.y == 0) {
            dy = -f32(y_padding) / 2.0;
        } else {
            tile_pos_px.y += i32(y_padding / 2u);
        }
    }

    let vf = (vec2<f32>(tile_pos_px) / vec2<f32>(f32(u.width_px), f32(u.height_px)) - vec2<f32>(0.5, 0.5)) * 2.0;
    out.pos = vec4<f32>(vf, 0.0, 1.0);

    let x = select(0.0, f32(u.glyph_advance), p.x != 0) + dx;
    let x1 = f32(glyph.x_offset);
    let x2 = x1 + f32(glyph.width);
    let vx = f32(glyph.width);
    let tx = select(-1.0, vx * (x1 - x) / (x1 - x2), glyph.width > 0u);

    let y = select(0.0, f32(u.glyph_height), p.y != 0) + dy;
    let y1 = f32(glyph.y_offset - 1);
    let y2 = y1 + f32(glyph.height);
    let vy = f32(glyph.height);
    let ty = select(-1.0, vy * (y1 - y) / (y1 - y2), glyph.height > 0u);

    out.v_tex_coords = vec2<f32>(tx, ty);
    out.v_cell_coords = vec2<f32>(p) + vec2<f32>(dx, dy) / vec2<f32>(f32(u.glyph_advance), f32(u.glyph_height));
    return out;
}

const GAMMA: vec3<f32> = vec3<f32>(1.0 / 2.2);

fn to_vec3(val: u32) -> vec3<f32> {
    return vec3<f32>(
        f32((val >> 16u) & 0xFFu) / 255.0,
        f32((val >> 8u) & 0xFFu) / 255.0,
        f32((val >> 0u) & 0xFFu) / 255.0,
    );
}

fn to_vec3_linear(val: u32) -> vec3<f32> {
    return pow(to_vec3(val), vec3<f32>(2.2));
}

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    let glyph = u.glyphs[in.v_glyph];
    var fg = to_vec3_linear(in.v_fg);
    var bg = to_vec3_linear(in.v_bg);

    if (in.v_is_cursor != 0u &&
        in.v_cell_coords.x >= 0.0 && in.v_cell_coords.x <= 1.0 &&
        in.v_cell_coords.y >= 0.0 && in.v_cell_coords.y <= 1.0)
    {
        if (u.cursor_shape == 0u) {
            // Block cursor: invert fg/bg
            let tmp = fg;
            fg = bg;
            bg = tmp;
        } else if (u.cursor_shape == 1u) {
            // Vertical bar cursor
            if (in.v_cell_coords.x < 0.18) {
                return vec4<f32>(pow(fg, GAMMA), 1.0);
            }
        } else if (u.cursor_shape == 2u) {
            // Horizontal underline cursor
            if (in.v_cell_coords.y < 0.15) {
                return vec4<f32>(pow(fg, GAMMA), 1.0);
            }
        }
    }

    var t = vec3<f32>(0.0);
    if (in.v_tex_coords.x >= 0.0 && in.v_tex_coords.x < f32(glyph.width) &&
        in.v_tex_coords.y > 0.0 && in.v_tex_coords.y <= f32(glyph.height))
    {
        let coord = vec2<i32>(
            i32(glyph.x0) + i32(in.v_tex_coords.x),
            i32(glyph.y0 + glyph.height) - i32(in.v_tex_coords.y),
        );
        t = textureLoad(font_tex, coord, 0).rgb;
    }

    let color = t * fg + (vec3<f32>(1.0) - t) * bg;
    return vec4<f32>(pow(color, GAMMA), 1.0);
}
