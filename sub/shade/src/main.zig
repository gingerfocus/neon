const std = @import("std");
const wgpu = @import("wgpu");
const builtin = @import("builtin");

const c = @cImport({
    @cInclude("GLFW/glfw3.h");
    if (builtin.os.tag == .linux) {
        @cDefine("GLFW_EXPOSE_NATIVE_WAYLAND", "1");
        @cDefine("GLFW_EXPOSE_NATIVE_X11", "1");
        @cInclude("GLFW/glfw3native.h");
    }
    if (builtin.os.tag == .macos) {
        @cInclude("objc/message.h");
    }
});

const Uniforms = extern struct {
    resolution: [2]f32,
    time: f32,
    _pad: f32 = 0,
};

const Demo = struct {
    instance: *wgpu.Instance,
    surface: *wgpu.Surface,
    adapter: *wgpu.Adapter,
    device: *wgpu.Device,
    queue: *wgpu.Queue,
    config: wgpu.SurfaceConfiguration,
    window: *c.GLFWwindow,
    uniform_buffer: *wgpu.Buffer,
    bind_group: *wgpu.BindGroup,
    start_time: i128,

    fn deinit(self: *Demo) void {
        self.bind_group.release();
        self.uniform_buffer.release();
        self.adapter.release();
        self.device.release();
        self.surface.release();
        self.instance.release();
        c.glfwDestroyWindow(self.window);
        c.glfwTerminate();
    }
};

fn getSurface(instance: *wgpu.Instance, window: *c.GLFWwindow) !*wgpu.Surface {
    switch (builtin.os.tag) {
        .macos => {
            const metal_layer = c.wgpu_create_surface_from_metal_layer(c.glfwGetCocoaWindow(window));
            return instance.createSurface(&wgpu.SurfaceDescriptor{
                .label = wgpu.StringView.fromSlice("surface"),
                .source = wgpu.SurfaceSource.metalLayer(metal_layer),
            });
        },
        .linux => {
            if (c.glfwGetPlatform() == c.GLFW_PLATFORM_WAYLAND) {
                const display = c.glfwGetWaylandDisplay();
                const surface = c.glfwGetWaylandWindow(window);
                return instance.createSurface(&wgpu.surfaceDescriptorFromWaylandSurface(.{
                    .display = display.?,
                    .surface = surface.?,
                    .label = "wayland surface",
                })).?;
            } else if (c.glfwGetPlatform() == c.GLFW_PLATFORM_X11) {
                const display = c.glfwGetX11Display();
                const surface = c.glfwGetX11Window(window);
                return instance.createSurface(&wgpu.surfaceDescriptorFromXlibWindow(.{
                    .label = "x11 surface",
                    .display = @ptrCast(display.?),
                    .window = @intCast(surface),
                })).?;
            }
            return error.UnsupportedPlatform;
        },
        .windows => {
            const hwnd = c.glfwGetWin32Window(window);
            return instance.createSurface(&wgpu.SurfaceDescriptor{
                .label = wgpu.StringView.fromSlice("surface"),
                .source = wgpu.SurfaceSource.windowsHWND(.{ .hinstance = null, .hwnd = hwnd }),
            });
        },
        else => return error.UnsupportedPlatform,
    }
}

fn handleFramebufferSize(window: ?*c.GLFWwindow, width: c_int, height: c_int) callconv(.c) void {
    if (width == 0 and height == 0) return;
    const demo = @as(?*Demo, @alignCast(@ptrCast(c.glfwGetWindowUserPointer(window)))) orelse return;
    demo.config.width = @intCast(width);
    demo.config.height = @intCast(height);
    demo.surface.configure(&demo.config);
}

pub fn main(init: std.process.Init) !void {
    const alloc = init.gpa;

    var args_iter = try std.process.Args.iterateAllocator(init.minimal.args, alloc);
    defer args_iter.deinit();
    _ = args_iter.next();
    const shader_path = args_iter.next() orelse {
        std.debug.print("usage: futureproof <shader.wgsl>\n", .{});
        return;
    };
    const file = try std.Io.Dir.cwd().openFile(init.io, shader_path, .{});
    defer file.close(init.io);
    const stat = try std.Io.File.stat(file, init.io);
    const shader_source = try alloc.allocSentinel(u8, stat.size, 0);
    _ = try std.Io.File.readPositionalAll(file, init.io, shader_source, 0);

    if (c.glfwInit() != c.GLFW_TRUE) {
        std.debug.print("Could not initialize glfw\n", .{});
        return;
    }

    const instance = wgpu.Instance.create(null) orelse {
        std.debug.print("Could not create wgpu instance\n", .{});
        return;
    };

    c.glfwWindowHint(c.GLFW_CLIENT_API, c.GLFW_NO_API);
    const window = c.glfwCreateWindow(640, 480, "shade", null, null) orelse {
        std.debug.print("Could not create window\n", .{});
        return;
    };

    const surface = try getSurface(instance, window);

    const adapter = (instance.requestAdapterSync(&wgpu.RequestAdapterOptions{
        .compatible_surface = surface,
    }, init.io, std.Io.Duration.fromMilliseconds(10))).adapter orelse {
        std.debug.print("Could not get adapter\n", .{});
        return;
    };

    const device = (adapter.requestDeviceSync(instance, &wgpu.DeviceDescriptor{
        .required_limits = null,
    }, init.io, std.Io.Duration.fromMilliseconds(10))).device orelse {
        std.debug.print("Could not get device\n", .{});
        return;
    };

    const queue = device.getQueue().?;

    const shader_module = device.createShaderModule(&wgpu.shaderModuleWGSLDescriptor(.{
        .code = shader_source,
    })).?;
    defer shader_module.release();

    const bind_group_layout = device.createBindGroupLayout(&wgpu.BindGroupLayoutDescriptor{
        .entry_count = 1,
        .entries = &.{wgpu.BindGroupLayoutEntry{
            .binding = 0,
            .visibility = wgpu.ShaderStages.vertex | wgpu.ShaderStages.fragment,
            .buffer = .{ .type = wgpu.BufferBindingType.uniform, .min_binding_size = @sizeOf(Uniforms) },
        }},
    }).?;
    defer bind_group_layout.release();

    const pipeline_layout = device.createPipelineLayout(&wgpu.PipelineLayoutDescriptor{
        .bind_group_layout_count = 1,
        .bind_group_layouts = &.{bind_group_layout},
    }).?;
    defer pipeline_layout.release();

    var surface_capabilities: wgpu.SurfaceCapabilities = undefined;
    _ = surface.getCapabilities(adapter, &surface_capabilities);

    const render_pipeline = device.createRenderPipeline(&wgpu.RenderPipelineDescriptor{
        .layout = pipeline_layout,
        .vertex = wgpu.VertexState{
            .module = shader_module,
            .entry_point = wgpu.StringView.fromSlice("vs_main"),
        },
        .fragment = &wgpu.FragmentState{
            .module = shader_module,
            .entry_point = wgpu.StringView.fromSlice("fs_main"),
            .target_count = 1,
            .targets = &.{wgpu.ColorTargetState{
                .format = surface_capabilities.formats[0],
            }},
        },
        .primitive = .{ .topology = wgpu.PrimitiveTopology.triangle_list },
        .multisample = .{ .count = 1, .mask = 0xFFFFFFFF },
    }).?;
    defer render_pipeline.release();

    const uniform_buffer = device.createBuffer(&wgpu.BufferDescriptor{
        .usage = wgpu.BufferUsages.uniform | wgpu.BufferUsages.copy_dst,
        .size = @sizeOf(Uniforms),
    }).?;

    const bind_group = device.createBindGroup(&wgpu.BindGroupDescriptor{
        .layout = bind_group_layout,
        .entry_count = 1,
        .entries = &.{wgpu.BindGroupEntry{
            .binding = 0,
            .buffer = uniform_buffer,
            .size = @sizeOf(Uniforms),
        }},
    }).?;

    var width: c_int = 0;
    var height: c_int = 0;
    c.glfwGetWindowSize(window, &width, &height);

    var config = wgpu.SurfaceConfiguration{
        .device = device,
        .usage = wgpu.TextureUsages.render_attachment,
        .format = surface_capabilities.formats[0],
        .present_mode = wgpu.PresentMode.fifo,
        .alpha_mode = surface_capabilities.alpha_modes[0],
        .width = @intCast(width),
        .height = @intCast(height),
    };
    surface.configure(&config);

    var demo = Demo{
        .instance = instance,
        .surface = surface,
        .adapter = adapter,
        .device = device,
        .queue = queue,
        .config = config,
        .window = window,
        .uniform_buffer = uniform_buffer,
        .bind_group = bind_group,
        .start_time = std.time.nanoTimestamp(),
    };
    defer demo.deinit();

    c.glfwSetWindowUserPointer(window, &demo);
    _ = c.glfwSetFramebufferSizeCallback(window, handleFramebufferSize);

    while (c.glfwWindowShouldClose(window) == 0) {
        c.glfwPollEvents();

        var surface_texture: wgpu.SurfaceTexture = undefined;
        surface.getCurrentTexture(&surface_texture);

        switch (surface_texture.status) {
            .success_optimal, .success_suboptimal => {},
            .timeout, .outdated, .lost => {
                if (surface_texture.texture != null) surface_texture.texture.?.release();
                c.glfwGetWindowSize(window, &width, &height);
                if (width != 0 and height != 0) {
                    demo.config.width = @intCast(width);
                    demo.config.height = @intCast(height);
                    surface.configure(&demo.config);
                }
                continue;
            },
            .out_of_memory, .device_lost => {
                std.debug.print("getCurrentTexture failed: {s}\n", .{@tagName(surface_texture.status)});
                return;
            },
            .@"error" => unreachable,
        }
        const frame = surface_texture.texture.?.createView(null).?;

        const elapsed: f32 = @floatFromInt(std.time.nanoTimestamp() - demo.start_time);
        const uniforms = Uniforms{
            .resolution = .{ @floatFromInt(demo.config.width), @floatFromInt(demo.config.height) },
            .time = elapsed / 1_000_000_000.0,
        };
        queue.writeBuffer(uniform_buffer, 0, &uniforms, @sizeOf(Uniforms));

        const command_encoder = device.createCommandEncoder(&wgpu.CommandEncoderDescriptor{}).?;
        const render_pass = command_encoder.beginRenderPass(&wgpu.RenderPassDescriptor{
            .color_attachment_count = 1,
            .color_attachments = &.{wgpu.ColorAttachment{
                .view = frame,
                .load_op = wgpu.LoadOp.clear,
                .store_op = wgpu.StoreOp.store,
                .clear_value = .{ .r = 0, .g = 0, .b = 0, .a = 1 },
            }},
        }).?;

        render_pass.setPipeline(render_pipeline);
        render_pass.setBindGroup(0, bind_group, 0, null);
        render_pass.draw(3, 1, 0, 0);
        render_pass.end();

        const command_buffer = command_encoder.finish(&wgpu.CommandBufferDescriptor{}).?;
        queue.submit(&.{command_buffer});
        _ = surface.present();

        frame.release();
        surface_texture.texture.?.release();
        command_buffer.release();
        render_pass.release();
        command_encoder.release();
    }
}
