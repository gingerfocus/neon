//! Renders a live, hot-reloaded shader file over its view. Only backends that
//! implement `drawShader` (currently wgpu) show anything; the rest ignore it.

const root = @import("../root.zig");

const State = root.State;
const Backend = root.Backend;
const View = root.Component.View;

pub fn render(self: *anyopaque, state: *State, writer: *Backend, view: View) void {
    _ = self;
    const shader = state.shader orelse return;
    writer.drawShader(view, shader.path);
}
