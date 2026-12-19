const root = @import("../root.zig");
const std = root.std;
const wgpu = @import("wgpu");
const lib = root.lib;
const trm = root.trm;

const builtin = @import("builtin");

const Backend = @import("Backend.zig");

pub const c = @cImport({
    @cInclude("GLFW/glfw3.h");
    if (builtin.os.tag == .linux) {
        @cDefine("GLFW_EXPOSE_NATIVE_WAYLAND", "1");
        @cInclude("GLFW/glfw3native.h");
    }
    @cInclude("ft2build.h");
    @cInclude("freetype/freetype.h");
});

const FONT_BYTES = @embedFile("font_ttf");
const BASE_FONT_SIZE: u32 = 16;
const ATLAS_SIZE: u32 = 512;
const MAX_CELLS: usize = 256 * 256;

const DEFAULT_FG: u32 = 0xECEFF4;
const DEFAULT_BG: u32 = 0x161920;

const Glyph = extern struct {
    x0: u32 = 0,
    y0: u32 = 0,
    width: u32 = 0,
    height: u32 = 0,
    x_offset: i32 = 0,
    y_offset: i32 = 0,
};

const Uniforms = extern struct {
    width_px: u32 = 900,
    height_px: u32 = 600,
    x_tiles: u32 = 1,
    y_tiles: u32 = 1,
    glyph_height: u32 = BASE_FONT_SIZE,
    glyph_advance: u32 = BASE_FONT_SIZE / 2,
    cursor_col: u32 = 0,
    cursor_row: u32 = 0,
    cursor_shape: u32 = 0,
    _pad0: u32 = 0,
    _pad1: u32 = 0,
    _pad2: u32 = 0,
    glyphs: [256]Glyph = [_]Glyph{.{}} ** 256,
};

const Cell = extern struct {
    glyph: u32 = ' ',
    fg: u32 = DEFAULT_FG,
    bg: u32 = DEFAULT_BG,
    flags: u32 = 0,
};

/// Appended after the user's shader source. WGSL declarations are order
/// independent, so the user's code can reference `neon` and must define
/// `mainImage`, and compiler line numbers still match the user's file.
const PREVIEW_PRELUDE =
    \\
    \\// ---- neon shader preview prelude -------------------------------------
    \\struct NeonShaderInputs {
    \\    resolution: vec2<f32>,
    \\    origin: vec2<f32>,
    \\    time: f32,
    \\    time_delta: f32,
    \\    frame: u32,
    \\    _pad: u32,
    \\};
    \\@group(0) @binding(0) var<uniform> neon: NeonShaderInputs;
    \\
    \\@vertex
    \\fn neon_preview_vs(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
    \\    let uv = vec2<f32>(f32((i << 1u) & 2u), f32(i & 2u));
    \\    return vec4<f32>(uv * 2.0 - 1.0, 0.0, 1.0);
    \\}
    \\
    \\@fragment
    \\fn neon_preview_fs(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    \\    let local = pos.xy - neon.origin;
    \\    let frag_coord = vec2<f32>(local.x, neon.resolution.y - local.y);
    \\    return vec4<f32>(mainImage(frag_coord).rgb, 1.0);
    \\}
    \\
;

const MAX_SHADER_BYTES = 1024 * 1024;

/// Mirrors `NeonShaderInputs` in `PREVIEW_PRELUDE`.
const PreviewUniforms = extern struct {
    resolution: [2]f32,
    origin: [2]f32,
    time: f32,
    time_delta: f32,
    frame: u32,
    _pad: u32 = 0,
};

const PixelRect = struct { x: u32, y: u32, w: u32, h: u32 };

/// State for the hot-reloaded shader preview.
const Preview = struct {
    /// Path of the shader currently shown, relative to cwd.
    path: std.ArrayListUnmanaged(u8) = .empty,
    /// Last successfully compiled pipeline. Kept when a reload fails so a typo
    /// doesn't blank the preview.
    pipeline: ?*wgpu.RenderPipeline = null,
    /// (mtime, size) of the file when it was last loaded, compiled or not.
    stamp: ?Stamp = null,
    /// Don't spam the log every frame while the file is missing.
    missing: bool = false,
    /// Region requested by `drawShader` this frame; reset on `render(.begin)`.
    rect: ?PixelRect = null,
    start_time: f64 = 0,
    last_time: f64 = 0,
    frame: u32 = 0,

    const Stamp = struct { mtime: i96, size: u64 };

    fn reset(self: *Preview) void {
        if (self.pipeline) |p| p.release();
        self.pipeline = null;
        self.stamp = null;
        self.missing = false;
        self.start_time = c.glfwGetTime();
        self.last_time = self.start_time;
        self.frame = 0;
    }
};

const ErrorScopeResult = struct {
    done: bool = false,
    failed: bool = false,
};

const FontAtlas = struct {
    tex: []u32,
    tex_size: u32,
    x: u32 = 1,
    y: u32 = 1,
    max_row_height: u32 = 0,
    glyph_height: u32,
    glyph_advance: u32 = 0,
    glyphs: [256]Glyph = [_]Glyph{.{}} ** 256,
    ft: c.FT_Library,
    face: c.FT_Face,

    fn init(allocator: std.mem.Allocator, font_size: u32, tex_size: u32) !FontAtlas {
        const tex = try allocator.alloc(u32, tex_size * tex_size);
        errdefer allocator.free(tex);
        @memset(tex, 0);

        var ft: c.FT_Library = undefined;
        if (c.FT_Init_FreeType(&ft) != 0) return error.FreeTypeInitFailed;
        errdefer _ = c.FT_Done_FreeType(ft);

        var face: c.FT_Face = undefined;
        if (c.FT_New_Memory_Face(ft, FONT_BYTES.ptr, @intCast(FONT_BYTES.len), 0, &face) != 0) {
            return error.FreeTypeFaceFailed;
        }
        if (c.FT_Set_Pixel_Sizes(face, font_size, font_size) != 0) {
            return error.FreeTypeSizeFailed;
        }

        var atlas = FontAtlas{
            .tex = tex,
            .tex_size = tex_size,
            .glyph_height = font_size,
            .ft = ft,
            .face = face,
        };

        var ch: u32 = 32;
        while (ch < 127) : (ch += 1) {
            atlas.addAsciiGlyph(ch);
        }
        if (atlas.glyph_advance == 0) atlas.glyph_advance = @max(font_size / 2, 1);

        return atlas;
    }

    fn deinit(self: *FontAtlas, allocator: std.mem.Allocator) void {
        _ = c.FT_Done_Face(self.face);
        _ = c.FT_Done_FreeType(self.ft);
        allocator.free(self.tex);
    }

    fn addAsciiGlyph(self: *FontAtlas, codepoint: u32) void {
        const char_index = c.FT_Get_Char_Index(self.face, codepoint);
        if (char_index == 0) return;
        if (c.FT_Load_Glyph(self.face, char_index, 0) != 0) return;
        if (c.FT_Render_Glyph(self.face.*.glyph, c.FT_RENDER_MODE_LCD) != 0) return;

        const glyph = self.face.*.glyph;
        const bmp = &glyph.*.bitmap;

        const advance: u32 = @intCast(@max(glyph.*.advance.x >> 6, 1));
        if (self.glyph_advance == 0) {
            self.glyph_advance = advance;
        }

        const bmp_width: u32 = bmp.*.width / 3;
        if (self.x + bmp_width + 1 >= self.tex_size) {
            self.y += self.max_row_height + 1;
            self.x = 1;
            self.max_row_height = 0;
        }
        if (self.y + bmp.*.rows >= self.tex_size) return;
        if (bmp.*.rows > self.max_row_height) self.max_row_height = bmp.*.rows;

        const pitch: usize = @intCast(bmp.*.pitch);
        var row: usize = 0;
        while (row < bmp.*.rows) : (row += 1) {
            var col: usize = 0;
            while (col < bmp_width) : (col += 1) {
                const p: u32 =
                    @as(u32, bmp.*.buffer[row * pitch + col * 3]) |
                    (@as(u32, bmp.*.buffer[row * pitch + col * 3 + 1]) << 8) |
                    (@as(u32, bmp.*.buffer[row * pitch + col * 3 + 2]) << 16);
                self.tex[self.x + col + self.tex_size * (row + self.y)] = p;
            }
        }

        const descender: i32 = @intCast(self.face.*.size.*.metrics.descender >> 6);
        self.glyphs[codepoint] = .{
            .x0 = self.x,
            .y0 = self.y,
            .width = bmp_width,
            .height = bmp.*.rows,
            .x_offset = glyph.*.bitmap_left,
            .y_offset = glyph.*.bitmap_top - @as(i32, @intCast(bmp.*.rows)) - descender,
        };
        self.x += bmp_width + 1;
    }
};

const Self = @This();

allocator: std.mem.Allocator,
window: *c.GLFWwindow,

instance: *wgpu.Instance,
device: *wgpu.Device,
surface: *wgpu.Surface,
queue: *wgpu.Queue,
surface_format: wgpu.TextureFormat,

font_tex: *wgpu.Texture,
font_tex_view: *wgpu.TextureView,
uniform_buffer: *wgpu.Buffer,
cell_buffer: *wgpu.Buffer,
bind_group: *wgpu.BindGroup,
pipeline: *wgpu.RenderPipeline,

font: FontAtlas,
pixel_density: u32 = 1,
uniforms: Uniforms = .{},
cells: []Cell,
uniforms_dirty: bool = true,

events: std.ArrayListUnmanaged(Backend.Event) = .empty,
closed: bool = false,

preview_bgl: *wgpu.BindGroupLayout,
preview_layout: *wgpu.PipelineLayout,
preview_uniform_buffer: *wgpu.Buffer,
preview_bind_group: *wgpu.BindGroup,
preview: Preview = .{},
preview_scope: ErrorScopeResult = .{},

const VTable = Backend.VTable{
    .render = render,
    .draw = draw,
    .getSize = getSize,
    .setCursor = setCursor,
    .poll = poll,
    .deinit = deinit,
    .drawShader = drawShader,
};

pub fn backend(self: *Self) Backend {
    return .{
        .dataptr = self,
        .vtable = &VTable,
    };
}

pub fn init(allocator: std.mem.Allocator) !*Self {
    if (c.glfwInit() != c.GLFW_TRUE) {
        return error.GlfwInitFailed;
    }

    c.glfwWindowHint(c.GLFW_CLIENT_API, c.GLFW_NO_API);
    const window = c.glfwCreateWindow(960, 640, "Neon", null, null) orelse {
        return error.WindowCreationFailed;
    };
    errdefer c.glfwDestroyWindow(window);

    var fb_w: c_int = 960;
    var fb_h: c_int = 640;
    var win_w: c_int = 960;
    c.glfwGetFramebufferSize(window, &fb_w, &fb_h);
    c.glfwGetWindowSize(window, &win_w, null);

    const width: u32 = @intCast(@max(fb_w, 1));
    const height: u32 = @intCast(@max(fb_h, 1));
    const density: u32 = if (win_w > 0) @max(width / @as(u32, @intCast(win_w)), 1) else 1;

    var font = try FontAtlas.init(allocator, BASE_FONT_SIZE * density, ATLAS_SIZE);
    errdefer font.deinit(allocator);

    const cells = try allocator.alloc(Cell, MAX_CELLS);
    errdefer allocator.free(cells);
    @memset(cells, Cell{});

    const self = try allocator.create(Self);
    errdefer allocator.destroy(self);

    self.* = .{
        .allocator = allocator,
        .window = window,
        .instance = undefined,
        .device = undefined,
        .surface = undefined,
        .queue = undefined,
        .surface_format = .bgra8_unorm,
        .font_tex = undefined,
        .font_tex_view = undefined,
        .uniform_buffer = undefined,
        .cell_buffer = undefined,
        .bind_group = undefined,
        .pipeline = undefined,
        .preview_bgl = undefined,
        .preview_layout = undefined,
        .preview_uniform_buffer = undefined,
        .preview_bind_group = undefined,
        .font = font,
        .pixel_density = density,
        .cells = cells,
    };

    try self.initWgpu(width, height);
    self.updateMetrics(width, height);

    c.glfwSetWindowUserPointer(window, self);
    _ = c.glfwSetFramebufferSizeCallback(window, framebufferSizeCb);
    _ = c.glfwSetKeyCallback(window, keyCb);
    _ = c.glfwSetWindowCloseCallback(window, windowCloseCb);

    return self;
}

fn deinit(dataptr: *anyopaque) void {
    const self: *Self = @ptrCast(@alignCast(dataptr));
    if (self.preview.pipeline) |p| p.release();
    self.preview.path.deinit(self.allocator);
    self.preview_bind_group.release();
    self.preview_uniform_buffer.release();
    self.preview_layout.release();
    self.preview_bgl.release();
    self.pipeline.release();
    self.bind_group.release();
    self.cell_buffer.release();
    self.uniform_buffer.release();
    self.font_tex_view.release();
    self.font_tex.release();
    self.surface.release();
    self.queue.release();
    self.device.release();
    self.instance.release();

    c.glfwDestroyWindow(self.window);
    c.glfwTerminate();

    self.font.deinit(self.allocator);
    self.allocator.free(self.cells);
    self.events.deinit(self.allocator);
    self.allocator.destroy(self);
}

fn pickSurfaceFormat(surface: *wgpu.Surface, adapter: *wgpu.Adapter) wgpu.TextureFormat {
    var caps: wgpu.SurfaceCapabilities = undefined;
    if (surface.getCapabilities(adapter, &caps) == .success and caps.format_count > 0) {
        defer caps.freeMembers();
        const formats = caps.formats[0..caps.format_count];
        for (formats) |fmt| {
            if (fmt == .bgra8_unorm or fmt == .rgba8_unorm) return fmt;
        }
        return formats[0];
    }
    return .bgra8_unorm;
}

fn initWgpu(self: *Self, width: u32, height: u32) !void {
    const instance = wgpu.Instance.create(null) orelse return error.InstanceCreationFailed;
    self.instance = instance;

    const wayland_display = c.glfwGetWaylandDisplay() orelse return error.WaylandDisplayUnavailable;
    const wayland_surface = c.glfwGetWaylandWindow(self.window) orelse return error.WaylandSurfaceUnavailable;

    const from_wayland = wgpu.SurfaceSourceWaylandSurface{
        .display = @ptrCast(wayland_display),
        .surface = @ptrCast(wayland_surface),
    };
    const surface_desc = wgpu.SurfaceDescriptor{
        .next_in_chain = &from_wayland.chain,
        .label = wgpu.StringView.fromSlice("neon wayland surface"),
    };
    const surface = instance.createSurface(&surface_desc) orelse return error.SurfaceCreationFailed;
    self.surface = surface;

    const adapter_res = instance.requestAdapterSync(&wgpu.RequestAdapterOptions{
        .compatible_surface = surface,
        .power_preference = .high_performance,
    }, 0);
    const adapter = switch (adapter_res.status) {
        .success => adapter_res.adapter orelse return error.AdapterRequestFailed,
        else => return error.AdapterRequestFailed,
    };
    defer adapter.release();

    self.surface_format = pickSurfaceFormat(surface, adapter);

    const device_res = adapter.requestDeviceSync(instance, &wgpu.DeviceDescriptor{
        .required_limits = null,
        // wgpu-native treats uncaptured errors as fatal by default
        .uncaptured_error_callback_info = .{ .callback = uncapturedErrorCb },
    }, 0);
    const device = switch (device_res.status) {
        .success => device_res.device orelse return error.DeviceRequestFailed,
        else => return error.DeviceRequestFailed,
    };
    self.device = device;
    self.queue = device.getQueue() orelse return error.QueueRequestFailed;

    const tex_size = wgpu.Extent3D{
        .width = self.font.tex_size,
        .height = self.font.tex_size,
        .depth_or_array_layers = 1,
    };
    self.font_tex = device.createTexture(&wgpu.TextureDescriptor{
        .size = tex_size,
        .mip_level_count = 1,
        .sample_count = 1,
        .dimension = .@"2d",
        .format = .rgba8_unorm,
        .usage = wgpu.TextureUsages.texture_binding | wgpu.TextureUsages.copy_dst,
        .label = wgpu.StringView.fromSlice("neon font atlas"),
    }) orelse return error.TextureCreationFailed;

    self.font_tex_view = self.font_tex.createView(&wgpu.TextureViewDescriptor{
        .label = wgpu.StringView.fromSlice("neon font atlas view"),
        .dimension = .@"2d",
        .format = .rgba8_unorm,
        .aspect = .all,
        .base_mip_level = 0,
        .mip_level_count = 1,
        .base_array_layer = 0,
        .array_layer_count = 1,
    }) orelse return error.TextureViewCreationFailed;

    self.uniform_buffer = device.createBuffer(&wgpu.BufferDescriptor{
        .label = wgpu.StringView.fromSlice("neon uniforms"),
        .size = @sizeOf(Uniforms),
        .usage = wgpu.BufferUsages.storage | wgpu.BufferUsages.copy_dst,
    }) orelse return error.BufferCreationFailed;

    self.cell_buffer = device.createBuffer(&wgpu.BufferDescriptor{
        .label = wgpu.StringView.fromSlice("neon cells"),
        .size = @sizeOf(Cell) * MAX_CELLS,
        .usage = wgpu.BufferUsages.storage | wgpu.BufferUsages.copy_dst,
    }) orelse return error.BufferCreationFailed;

    const bgl_entries = [_]wgpu.BindGroupLayoutEntry{
        .{
            .binding = 0,
            .visibility = wgpu.ShaderStages.fragment,
            .texture = .{
                .sample_type = .float,
                .view_dimension = .@"2d",
                .multisampled = @intFromBool(false),
            },
        },
        .{
            .binding = 1,
            .visibility = wgpu.ShaderStages.vertex | wgpu.ShaderStages.fragment,
            .buffer = .{ .type = .read_only_storage },
        },
        .{
            .binding = 2,
            .visibility = wgpu.ShaderStages.vertex,
            .buffer = .{ .type = .read_only_storage },
        },
    };
    const bind_group_layout = device.createBindGroupLayout(&wgpu.BindGroupLayoutDescriptor{
        .label = wgpu.StringView.fromSlice("neon grid bgl"),
        .entries = &bgl_entries,
        .entry_count = bgl_entries.len,
    }) orelse return error.BindGroupLayoutCreationFailed;
    defer bind_group_layout.release();

    const bg_entries = [_]wgpu.BindGroupEntry{
        .{ .binding = 0, .texture_view = self.font_tex_view },
        .{ .binding = 1, .buffer = self.uniform_buffer, .offset = 0, .size = @sizeOf(Uniforms) },
        .{ .binding = 2, .buffer = self.cell_buffer, .offset = 0, .size = @sizeOf(Cell) * MAX_CELLS },
    };
    self.bind_group = device.createBindGroup(&wgpu.BindGroupDescriptor{
        .label = wgpu.StringView.fromSlice("neon grid bg"),
        .layout = bind_group_layout,
        .entries = &bg_entries,
        .entry_count = bg_entries.len,
    }) orelse return error.BindGroupCreationFailed;

    const shader_module = device.createShaderModule(&wgpu.shaderModuleWGSLDescriptor(.{
        .code = @embedFile("wgpu_grid.wgsl"),
        .label = "wgpu_grid.wgsl",
    })) orelse return error.ShaderModuleCreationFailed;
    defer shader_module.release();

    const bgls = [_]*wgpu.BindGroupLayout{bind_group_layout};
    const pipeline_layout = device.createPipelineLayout(&wgpu.PipelineLayoutDescriptor{
        .label = wgpu.StringView.fromSlice("neon grid pipeline layout"),
        .bind_group_layouts = &bgls,
        .bind_group_layout_count = bgls.len,
    }) orelse return error.PipelineLayoutCreationFailed;
    defer pipeline_layout.release();

    const color_targets = [_]wgpu.ColorTargetState{
        .{
            .format = self.surface_format,
            .blend = &wgpu.BlendState.replace,
            .write_mask = wgpu.ColorWriteMasks.all,
        },
    };

    self.pipeline = device.createRenderPipeline(&wgpu.RenderPipelineDescriptor{
        .label = wgpu.StringView.fromSlice("neon grid pipeline"),
        .layout = pipeline_layout,
        .vertex = .{
            .module = shader_module,
            .entry_point = wgpu.StringView.fromSlice("vs_main"),
        },
        .fragment = &.{
            .module = shader_module,
            .entry_point = wgpu.StringView.fromSlice("fs_main"),
            .target_count = color_targets.len,
            .targets = &color_targets,
        },
        .primitive = .{
            .topology = .triangle_list,
            .cull_mode = .none,
        },
        .multisample = .{},
    }) orelse return error.PipelineCreationFailed;

    try self.initPreview();

    self.uploadFontAtlas();
    self.configureSurface(width, height);
}

fn initPreview(self: *Self) !void {
    const device = self.device;

    self.preview_uniform_buffer = device.createBuffer(&wgpu.BufferDescriptor{
        .label = wgpu.StringView.fromSlice("neon preview uniforms"),
        .size = @sizeOf(PreviewUniforms),
        .usage = wgpu.BufferUsages.uniform | wgpu.BufferUsages.copy_dst,
    }) orelse return error.BufferCreationFailed;

    const bgl_entries = [_]wgpu.BindGroupLayoutEntry{.{
        .binding = 0,
        .visibility = wgpu.ShaderStages.vertex | wgpu.ShaderStages.fragment,
        .buffer = .{ .type = .uniform },
    }};
    self.preview_bgl = device.createBindGroupLayout(&wgpu.BindGroupLayoutDescriptor{
        .label = wgpu.StringView.fromSlice("neon preview bgl"),
        .entries = &bgl_entries,
        .entry_count = bgl_entries.len,
    }) orelse return error.BindGroupLayoutCreationFailed;

    const bg_entries = [_]wgpu.BindGroupEntry{
        .{ .binding = 0, .buffer = self.preview_uniform_buffer, .offset = 0, .size = @sizeOf(PreviewUniforms) },
    };
    self.preview_bind_group = device.createBindGroup(&wgpu.BindGroupDescriptor{
        .label = wgpu.StringView.fromSlice("neon preview bg"),
        .layout = self.preview_bgl,
        .entries = &bg_entries,
        .entry_count = bg_entries.len,
    }) orelse return error.BindGroupCreationFailed;

    const bgls = [_]*wgpu.BindGroupLayout{self.preview_bgl};
    self.preview_layout = device.createPipelineLayout(&wgpu.PipelineLayoutDescriptor{
        .label = wgpu.StringView.fromSlice("neon preview pipeline layout"),
        .bind_group_layouts = &bgls,
        .bind_group_layout_count = bgls.len,
    }) orelse return error.PipelineLayoutCreationFailed;
}

fn uncapturedErrorCb(
    _: ?*wgpu.Device,
    error_type: wgpu.ErrorType,
    message: wgpu.StringView,
    _: ?*anyopaque,
    _: ?*anyopaque,
) callconv(.c) void {
    root.log(@src(), .err, "wgpu {s} error: {s}", .{ @tagName(error_type), message.toSlice() orelse "" });
}

fn popErrorScopeCb(
    status: wgpu.PopErrorScopeStatus,
    error_type: wgpu.ErrorType,
    message: wgpu.StringView,
    userdata1: ?*anyopaque,
    _: ?*anyopaque,
) callconv(.c) void {
    const result: *ErrorScopeResult = @ptrCast(@alignCast(userdata1 orelse return));
    result.done = true;
    if (status == .success and error_type != .no_error) {
        result.failed = true;
        root.log(@src(), .err, "shader preview: {s}", .{message.toSlice() orelse "unknown error"});
    }
}

/// Compile `source` (the user's file) into a preview pipeline. Errors are
/// captured in a validation scope and logged instead of crashing.
fn compilePreview(self: *Self, source: []const u8) ?*wgpu.RenderPipeline {
    const code = std.mem.concat(self.allocator, u8, &.{ source, "\n", PREVIEW_PRELUDE }) catch return null;
    defer self.allocator.free(code);

    self.device.pushErrorScope(.validation);

    const wgsl = wgpu.ShaderSourceWGSL{ .code = wgpu.StringView.fromSlice(code) };
    const module = self.device.createShaderModule(&wgpu.ShaderModuleDescriptor{
        .next_in_chain = &wgsl.chain,
        .label = wgpu.StringView.fromSlice(self.preview.path.items),
    });

    const color_targets = [_]wgpu.ColorTargetState{.{
        .format = self.surface_format,
        .blend = &wgpu.BlendState.replace,
        .write_mask = wgpu.ColorWriteMasks.all,
    }};

    const pipeline = if (module) |m| self.device.createRenderPipeline(&wgpu.RenderPipelineDescriptor{
        .label = wgpu.StringView.fromSlice("neon preview pipeline"),
        .layout = self.preview_layout,
        .vertex = .{
            .module = m,
            .entry_point = wgpu.StringView.fromSlice("neon_preview_vs"),
        },
        .fragment = &.{
            .module = m,
            .entry_point = wgpu.StringView.fromSlice("neon_preview_fs"),
            .target_count = color_targets.len,
            .targets = &color_targets,
        },
        .primitive = .{
            .topology = .triangle_list,
            .cull_mode = .none,
        },
        .multisample = .{},
    }) else null;
    if (module) |m| m.release();

    // lives in self, so a late callback never writes to a dead stack frame
    self.preview_scope = .{};
    _ = self.device.popErrorScope(.{ .callback = popErrorScopeCb, .userdata1 = &self.preview_scope });
    self.instance.processEvents();

    if (self.preview_scope.failed or pipeline == null) {
        if (pipeline) |p| p.release();
        return null;
    }
    return pipeline;
}

/// Recompile the preview if its file changed since it was last loaded.
fn reloadPreviewIfChanged(self: *Self) void {
    const path = self.preview.path.items;
    const cwd = std.Io.Dir.cwd();

    const stat = cwd.statFile(root.io, path, .{}) catch |err| {
        if (!self.preview.missing) {
            root.log(@src(), .err, "shader preview: cannot stat {s}: {}", .{ path, err });
            self.preview.missing = true;
        }
        return;
    };
    self.preview.missing = false;

    const stamp = Preview.Stamp{ .mtime = stat.mtime.nanoseconds, .size = stat.size };
    if (self.preview.stamp) |old| {
        if (old.mtime == stamp.mtime and old.size == stamp.size) return;
    }
    // recorded even if compilation fails so a broken file isn't rebuilt every frame
    self.preview.stamp = stamp;

    const source = cwd.readFileAlloc(root.io, path, self.allocator, .limited(MAX_SHADER_BYTES)) catch |err| {
        root.log(@src(), .err, "shader preview: cannot read {s}: {}", .{ path, err });
        return;
    };
    defer self.allocator.free(source);

    const pipeline = self.compilePreview(source) orelse return;
    if (self.preview.pipeline) |old| old.release();
    self.preview.pipeline = pipeline;
    root.log(@src(), .info, "shader preview: loaded {s}", .{path});
}

/// Map a cell region to framebuffer pixels, matching the padding rules in
/// `wgpu_grid.wgsl` (the top and bottom rows and the last column are stretched
/// to the window edge).
fn cellRectToPixels(self: *const Self, view: lib.Vec4) ?PixelRect {
    const u = self.uniforms;
    const x_tiles: usize = u.x_tiles;
    const y_tiles: usize = u.y_tiles;
    const adv: usize = u.glyph_advance;
    const gh: usize = u.glyph_height;
    const width: usize = u.width_px;
    const height: usize = u.height_px;

    const c0 = @min(view.x, x_tiles);
    const c1 = @min(view.x +| view.w, x_tiles);
    const r0 = @min(view.y, y_tiles);
    const r1 = @min(view.y +| view.h, y_tiles);
    if (c1 <= c0 or r1 <= r0) return null;

    const pad_y = height -| gh * y_tiles;
    const top_off = pad_y - pad_y / 2;

    const x0 = @min(c0 * adv, width);
    const x1 = if (c1 == x_tiles) width else @min(c1 * adv, width);
    const y0 = if (r0 == 0) 0 else @min(r0 * gh + top_off, height);
    const y1 = if (r1 == y_tiles) height else @min(r1 * gh + top_off, height);
    if (x1 <= x0 or y1 <= y0) return null;

    return .{
        .x = @intCast(x0),
        .y = @intCast(y0),
        .w = @intCast(x1 - x0),
        .h = @intCast(y1 - y0),
    };
}

fn drawShader(dataptr: *anyopaque, view: lib.Vec4, path: []const u8) void {
    const self: *Self = @ptrCast(@alignCast(dataptr));
    if (!std.mem.eql(u8, self.preview.path.items, path)) {
        self.preview.path.clearRetainingCapacity();
        self.preview.path.appendSlice(self.allocator, path) catch return;
        self.preview.reset();
    }
    self.preview.rect = self.cellRectToPixels(view);
}

fn configureSurface(self: *Self, width: u32, height: u32) void {
    if (width == 0 or height == 0) return;
    self.surface.configure(&wgpu.SurfaceConfiguration{
        .width = width,
        .height = height,
        .device = self.device,
        .format = self.surface_format,
        .usage = wgpu.TextureUsages.render_attachment,
        .present_mode = .fifo,
        .alpha_mode = .auto,
    });
}

fn uploadFontAtlas(self: *Self) void {
    const tex_size = wgpu.Extent3D{
        .width = self.font.tex_size,
        .height = self.font.tex_size,
        .depth_or_array_layers = 1,
    };
    self.queue.writeTexture(
        &wgpu.TexelCopyTextureInfo{
            .texture = self.font_tex,
            .mip_level = 0,
            .origin = .{ .x = 0, .y = 0, .z = 0 },
            .aspect = .all,
        },
        @ptrCast(self.font.tex.ptr),
        self.font.tex.len * @sizeOf(u32),
        &wgpu.TexelCopyBufferLayout{
            .offset = 0,
            .bytes_per_row = self.font.tex_size * @sizeOf(u32),
            .rows_per_image = self.font.tex_size,
        },
        &tex_size,
    );
}

fn updateMetrics(self: *Self, width: u32, height: u32) void {
    if (width == 0 or height == 0) return;
    self.uniforms.width_px = width;
    self.uniforms.height_px = height;
    self.uniforms.glyph_height = self.font.glyph_height;
    self.uniforms.glyph_advance = self.font.glyph_advance;
    self.uniforms.glyphs = self.font.glyphs;

    const x_tiles = @max(width / @max(self.font.glyph_advance, 1), 1);
    const y_tiles = @max(height / @max(self.font.glyph_height, 1), 1);
    self.uniforms.x_tiles = @min(x_tiles, 256);
    self.uniforms.y_tiles = @min(y_tiles, 256);
    self.uniforms_dirty = true;
}

fn packColor(color: ?Backend.Color, fallback: u32) u32 {
    const col = color orelse return fallback;
    const rgb = col.toRgb();
    return (@as(u32, rgb[0]) << 16) | (@as(u32, rgb[1]) << 8) | @as(u32, rgb[2]);
}

fn render(dataptr: *anyopaque, mode: Backend.VTable.RenderMode) void {
    const self: *Self = @ptrCast(@alignCast(dataptr));
    switch (mode) {
        .begin => {
            const total = @min(@as(usize, self.uniforms.x_tiles) * @as(usize, self.uniforms.y_tiles), MAX_CELLS);
            @memset(self.cells[0..total], Cell{});
            self.uniforms.cursor_shape = 3; // hidden unless setCursor is called
            self.preview.rect = null; // hidden unless drawShader is called
        },
        .end => {
            if (self.uniforms.width_px == 0 or self.uniforms.height_px == 0) return;

            const total: u32 = @intCast(@min(@as(usize, self.uniforms.x_tiles) * @as(usize, self.uniforms.y_tiles), MAX_CELLS));
            if (total == 0) return;

            self.queue.writeBuffer(self.uniform_buffer, 0, @ptrCast(&self.uniforms), @sizeOf(Uniforms));
            self.uniforms_dirty = false;
            self.queue.writeBuffer(self.cell_buffer, 0, @ptrCast(self.cells.ptr), @sizeOf(Cell) * total);

            if (self.preview.rect != null) self.reloadPreviewIfChanged();
            const preview_rect: ?PixelRect = if (self.preview.pipeline != null) self.preview.rect else null;
            if (preview_rect) |rect| {
                const now = c.glfwGetTime();
                const pu = PreviewUniforms{
                    .resolution = .{ @floatFromInt(rect.w), @floatFromInt(rect.h) },
                    .origin = .{ @floatFromInt(rect.x), @floatFromInt(rect.y) },
                    .time = @floatCast(now - self.preview.start_time),
                    .time_delta = @floatCast(now - self.preview.last_time),
                    .frame = self.preview.frame,
                };
                self.preview.last_time = now;
                self.preview.frame +%= 1;
                self.queue.writeBuffer(self.preview_uniform_buffer, 0, @ptrCast(&pu), @sizeOf(PreviewUniforms));
            }

            var frame: wgpu.SurfaceTexture = undefined;
            self.surface.getCurrentTexture(&frame);
            switch (frame.status) {
                .success_optimal, .success_suboptimal => {},
                .outdated, .lost => {
                    if (frame.texture) |t| t.release();
                    self.configureSurface(self.uniforms.width_px, self.uniforms.height_px);
                    return;
                },
                else => {
                    if (frame.texture) |t| t.release();
                    return;
                },
            }
            const texture = frame.texture orelse return;
            defer texture.release();

            const view = texture.createView(null) orelse return;
            defer view.release();

            const encoder = self.device.createCommandEncoder(&wgpu.CommandEncoderDescriptor{
                .label = wgpu.StringView.fromSlice("neon encoder"),
            }) orelse return;
            defer encoder.release();

            const attachments = [_]wgpu.ColorAttachment{
                .{
                    .view = view,
                    .load_op = .clear,
                    .store_op = .store,
                    .clear_value = .{ .r = 0.086, .g = 0.098, .b = 0.125, .a = 1.0 },
                },
            };
            const rpass = encoder.beginRenderPass(&wgpu.RenderPassDescriptor{
                .label = wgpu.StringView.fromSlice("neon render pass"),
                .color_attachment_count = attachments.len,
                .color_attachments = &attachments,
            }) orelse return;

            rpass.setPipeline(self.pipeline);
            rpass.setBindGroup(0, self.bind_group, 0, null);
            rpass.draw(total * 6, 1, 0, 0);

            if (preview_rect) |rect| {
                rpass.setPipeline(self.preview.pipeline.?);
                rpass.setBindGroup(0, self.preview_bind_group, 0, null);
                rpass.setViewport(
                    @floatFromInt(rect.x),
                    @floatFromInt(rect.y),
                    @floatFromInt(rect.w),
                    @floatFromInt(rect.h),
                    0.0,
                    1.0,
                );
                rpass.setScissorRect(rect.x, rect.y, rect.w, rect.h);
                rpass.draw(3, 1, 0, 0);
            }

            rpass.end();
            rpass.release();

            const cmds = encoder.finish(null) orelse return;
            defer cmds.release();
            self.queue.submit(&.{cmds});
            _ = self.surface.present();
        },
    }
}

fn draw(dataptr: *anyopaque, pos: lib.Vec2, node: Backend.Node) void {
    const self: *Self = @ptrCast(@alignCast(dataptr));
    if (pos.col >= self.uniforms.x_tiles or pos.row >= self.uniforms.y_tiles) return;
    const idx = pos.row * self.uniforms.x_tiles + pos.col;
    if (idx >= MAX_CELLS) return;

    const fg = packColor(node.foreground, DEFAULT_FG);
    const bg = packColor(node.background, DEFAULT_BG);

    switch (node.content) {
        .Text => |ch| {
            self.cells[idx] = .{
                .glyph = if (ch >= 32 and ch < 127) ch else ' ',
                .fg = fg,
                .bg = bg,
                .flags = 0,
            };
        },
        .None => {
            self.cells[idx] = .{
                .glyph = ' ',
                .fg = fg,
                .bg = bg,
                .flags = 0,
            };
        },
        else => {},
    }
}

fn getSize(dataptr: *anyopaque) lib.Vec2 {
    const self: *const Self = @ptrCast(@alignCast(dataptr));
    return .{
        .row = self.uniforms.y_tiles,
        .col = self.uniforms.x_tiles,
    };
}

fn setCursor(dataptr: *anyopaque, pos: lib.Vec2, cursor_type: Backend.VTable.CursorType) void {
    const self: *Self = @ptrCast(@alignCast(dataptr));
    self.uniforms.cursor_col = @intCast(pos.col);
    self.uniforms.cursor_row = @intCast(pos.row);
    self.uniforms.cursor_shape = switch (cursor_type) {
        .SteadyBar, .BlinkingBar => 1,
        .SteadyUnderScore, .BlinkingUnderScore => 2,
        else => 0,
    };
    self.uniforms_dirty = true;
}

fn poll(dataptr: *anyopaque, timeout: i32) Backend.Event {
    const self: *Self = @ptrCast(@alignCast(dataptr));

    if (self.closed or c.glfwWindowShouldClose(self.window) != 0) {
        return .End;
    }

    if (self.events.items.len == 0) {
        var wait_ms = timeout;
        if (self.preview.rect != null) {
            // keep animating, or keep watching the file for a fixed version
            const cap: i32 = if (self.preview.pipeline != null) 16 else 250;
            wait_ms = @min(wait_ms, cap);
        }
        if (wait_ms <= 0) {
            c.glfwPollEvents();
        } else {
            const seconds = @as(f64, @floatFromInt(wait_ms)) / 1000.0;
            c.glfwWaitEventsTimeout(seconds);
        }
    }

    if (self.closed or c.glfwWindowShouldClose(self.window) != 0) {
        return .End;
    }

    if (self.events.items.len > 0) {
        return self.events.orderedRemove(0);
    }

    return .Timeout;
}

fn toUpper(ch: u8) u8 {
    return switch (ch) {
        'a'...'z' => ch - ('a' - 'A'),
        '`' => '~',
        '1' => '!',
        '2' => '@',
        '3' => '#',
        '4' => '$',
        '5' => '%',
        '6' => '^',
        '7' => '&',
        '8' => '*',
        '9' => '(',
        '0' => ')',
        '-' => '_',
        '=' => '+',
        '[' => '{',
        ']' => '}',
        '\\' => '|',
        ';' => ':',
        '\'' => '"',
        ',' => '<',
        '.' => '>',
        '/' => '?',
        else => ch,
    };
}

fn translateGlfwKey(key: c_int, mods: c_int) ?trm.KeyEvent {
    var key_mods = trm.KeyModifiers{
        .ctrl = (mods & c.GLFW_MOD_CONTROL) != 0,
        .altr = (mods & c.GLFW_MOD_ALT) != 0,
        .shft = (mods & c.GLFW_MOD_SHIFT) != 0,
        .supr = (mods & c.GLFW_MOD_SUPER) != 0,
    };

    const ch: u8 = switch (key) {
        c.GLFW_KEY_ENTER, c.GLFW_KEY_KP_ENTER => trm.KeySymbol.Return.toBits(),
        c.GLFW_KEY_BACKSPACE => trm.KeySymbol.Backspace.toBits(),
        c.GLFW_KEY_ESCAPE => trm.KeySymbol.Esc.toBits(),
        c.GLFW_KEY_TAB => trm.KeySymbol.Tab.toBits(),
        c.GLFW_KEY_SPACE => trm.KeySymbol.Space.toBits(),
        else => blk: {
            if (key >= 33 and key <= 126) {
                var ascii: u8 = @intCast(key);
                if (ascii >= 'A' and ascii <= 'Z') {
                    ascii = ascii + ('a' - 'A');
                }
                if (key_mods.shft) {
                    ascii = toUpper(ascii);
                    key_mods.shft = false;
                }
                break :blk ascii;
            }
            return null;
        },
    };

    return .{
        .character = ch,
        .modifiers = key_mods,
    };
}

export fn framebufferSizeCb(w: ?*c.GLFWwindow, width_i: c_int, height_i: c_int) void {
    const ptr = c.glfwGetWindowUserPointer(w) orelse return;
    const self: *Self = @ptrCast(@alignCast(ptr));
    if (width_i <= 0 or height_i <= 0) return;

    const width: u32 = @intCast(width_i);
    const height: u32 = @intCast(height_i);

    var win_w: c_int = 0;
    c.glfwGetWindowSize(w, &win_w, null);
    const density: u32 = if (win_w > 0) @max(width / @as(u32, @intCast(win_w)), 1) else 1;
    if (density != self.pixel_density) {
        self.pixel_density = density;
        if (FontAtlas.init(self.allocator, BASE_FONT_SIZE * density, ATLAS_SIZE)) |new_font| {
            self.font.deinit(self.allocator);
            self.font = new_font;
            self.uploadFontAtlas();
        } else |_| {}
    }

    self.configureSurface(width, height);
    self.updateMetrics(width, height);
    self.events.append(self.allocator, .Resize) catch {};
}

export fn keyCb(w: ?*c.GLFWwindow, key: c_int, scancode: c_int, action: c_int, mods: c_int) void {
    _ = scancode;
    if (action != c.GLFW_PRESS and action != c.GLFW_REPEAT) return;
    const ptr = c.glfwGetWindowUserPointer(w) orelse return;
    const self: *Self = @ptrCast(@alignCast(ptr));
    if (translateGlfwKey(key, mods)) |ke| {
        self.events.append(self.allocator, .{ .Key = ke }) catch {};
    }
}

export fn windowCloseCb(w: ?*c.GLFWwindow) void {
    const ptr = c.glfwGetWindowUserPointer(w) orelse return;
    const self: *Self = @ptrCast(@alignCast(ptr));
    self.closed = true;
    self.events.append(self.allocator, .End) catch {};
}
