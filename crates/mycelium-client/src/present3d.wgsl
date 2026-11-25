// Sample the logical canvas at pixel centres inside the letterbox viewport.
struct Pixel {
    @builtin(position) position: vec4f,
    @location(0) uv: vec2f,
}

@vertex fn vertex(@builtin(vertex_index) i: u32) -> Pixel {
    let uv = vec2f(f32((i << 1u) & 2u), f32(i & 2u));
    return Pixel(vec4f(uv * vec2f(2, -2) + vec2f(-1, 1), 0, 1), uv);
}

@group(0) @binding(0) var canvas: texture_2d<f32>;
@fragment fn color(pixel: Pixel) -> @location(0) vec4f {
    let size = vec2i(textureDimensions(canvas));
    let source = clamp(vec2i(pixel.uv * vec2f(size)), vec2i(0), size - 1);
    return textureLoad(canvas, source, 0);
}
