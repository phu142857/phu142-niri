
// Applies the alpha only to the background of a window, for which dark pixels are taken. Takes and
// returns a premultiplied color.
vec4 niri_background_alpha(vec4 color, float alpha) {
    if (color.a <= 0.0)
        return color * alpha;

    // The strongest channel rather than the luminance, since a blue link is content too.
    float value = max(color.r, max(color.g, color.b)) / color.a;

    // Text keeps its brightness. Dim text additionally lets through what is behind like the
    // background around it does, otherwise it would be hard to see in front of something bright.
    float brightness = mix(alpha, 1.0, smoothstep(0.2, 0.5, value));
    float opacity = mix(alpha, 1.0, smoothstep(0.5, 0.85, value));
    return vec4(color.rgb * brightness, color.a * opacity);
}
