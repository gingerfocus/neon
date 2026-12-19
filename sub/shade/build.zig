const std = @import("std");

pub fn build(b: *std.Build) void {
    const target = b.standardTargetOptions(.{});
    const optimize = b.standardOptimizeOption(.{});

    const wgpu_dep = b.dependency("wgpu_native_zig", .{
        .target = target,
        .optimize = optimize,
        .link_mode = .static,
    });

    const root_mod = b.createModule(.{
        .root_source_file = b.path("src/main.zig"),
        .target = target,
        .optimize = optimize,
        .link_libc = true,
        .imports = &.{
            .{ .name = "wgpu", .module = wgpu_dep.module("wgpu") },
        },
    });

    root_mod.linkSystemLibrary("glfw", .{});

    const exe = b.addExecutable(.{
        .name = "futureproof",
        .root_module = root_mod,
    });

    b.installArtifact(exe);

    const run = b.addRunArtifact(exe);
    if (b.args) |args| run.addArgs(args);
    run.getEnvMap().put("RUST_BACKTRACE", "1") catch @panic("OOM");
    const run_step = b.step("run", "Run the app");
    run_step.dependOn(&run.step);

    const check = b.step("check", "Lsp Check Step");
    check.dependOn(&exe.step);
}
