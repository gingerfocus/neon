// Example shader for neon's live preview (wgpu backend only).
//
//   :shader etc/shaders/example.wgsl          preview over the editor
//   :shader etc/shaders/example.wgsl right    preview over the right half
//   :shader % right                           preview the current buffer
//   :shader off
//
// The file is reloaded whenever it changes on disk. If it fails to compile the
// error is logged and the last working version keeps running.
//
// Define `mainImage`; `frag_coord` is in pixels with the origin at the
// bottom-left of the preview. These inputs are available:
//
//   neon.resolution : vec2<f32>  preview size in pixels
//   neon.time       : f32        seconds since the preview was opened
//   neon.time_delta : f32        seconds since the previous frame
//   neon.frame      : u32        frame counter

fn mainImage(frag_coord: vec2<f32>) -> vec4<f32> {
    let uv = frag_coord / neon.resolution;
    let t = neon.time;

    let p = (frag_coord - 0.5 * neon.resolution) / neon.resolution.y;
    let r = length(p);
    let a = atan2(p.y, p.x);

    let wave = 0.5 + 0.5 * sin(10.0 * r - 3.0 * t + 3.0 * sin(a * 3.0 + t));
    let col = 0.5 + 0.5 * cos(t + vec3<f32>(uv.x, uv.y, uv.x) * 3.0 + vec3<f32>(0.0, 2.0, 4.0));

    return vec4<f32>(col * wave, 1.0);
}
