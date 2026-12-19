const std = @import("std");

const root = @import("../root.zig");
const Lua = root.Lua;

pub fn quit(_: ?*Lua.State) callconv(.c) c_int {
    std.log.debug("quitting", .{});
    root.state().config.QUIT = true;
    return 0;
}

const sys = Lua.sys;

fn optString(L: ?*Lua.State, idx: c_int) ?[]const u8 {
    if (sys.lua_type(L, idx) != sys.LUA_TSTRING) return null;
    var len: usize = undefined;
    const ptr = sys.lua_tolstring(L, idx, &len);
    return ptr[0..len];
}

/// neon.shader.open(path?, layout?)
///
/// Live preview a WGSL shader file, reloading it whenever it changes on disk.
/// `path` defaults to the current buffer's file ("%" also means the current
/// buffer). `layout` is "full" (default) or "right".
pub fn shaderOpen(L: ?*Lua.State) callconv(.c) c_int {
    const state = root.state();

    var path = optString(L, 1) orelse "%";
    if (std.mem.eql(u8, path, "%")) {
        path = state.getCurrentBuffer().filename orelse {
            root.log(@src(), .err, "shader.open: current buffer has no file", .{});
            return 0;
        };
    }

    const layout_name = optString(L, 2) orelse "full";
    const layout = std.meta.stringToEnum(root.State.ShaderView.Layout, layout_name) orelse {
        root.log(@src(), .err, "shader.open: unknown layout \"{s}\" (use full or right)", .{layout_name});
        return 0;
    };

    state.openShader(path, layout) catch |err| {
        root.log(@src(), .err, "shader.open: {}", .{err});
    };
    return 0;
}

/// neon.shader.close()
pub fn shaderClose(_: ?*Lua.State) callconv(.c) c_int {
    root.state().closeShader() catch |err| {
        root.log(@src(), .err, "shader.close: {}", .{err});
    };
    return 0;
}
