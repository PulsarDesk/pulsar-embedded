// Pulsar PS5 title: the UI layer (row-linear RGBA8, straight alpha, uw x uh, `overlay[]`) at a pixel of a
// width x height screen. GPL-3.0-or-later.
//
// The same size: the pixel itself (bit for bit with the CPU). Twice the size (4K): each pixel doubled (sharp).
// Otherwise (1440p) bilinear; `blend` weighs the colours by alpha (premultiplied), so transparent pixels do not
// darken an edge; without `blend` (the UI alone, opaque) every channel is filtered.

uint ui_pack(vec4 v) {
	uvec4 u = uvec4(clamp(v + 0.5, vec4(0.0), vec4(255.0)));
	return u.r | (u.g << 8) | (u.b << 16) | (u.a << 24);
}

vec4 ui_unpack(uint c) { return vec4(float(c & 255u), float((c >> 8) & 255u), float((c >> 16) & 255u), float(c >> 24)); }

uint ui_at(uint x, uint y, uint width, uint height, uint uw, uint uh, uint ostride, bool blend) {
	if (uw == width && uh == height) return overlay[y * ostride + x];
	if (uw * 2u == width && uh * 2u == height) return overlay[(y >> 1) * ostride + (x >> 1)];
	float fx = clamp((float(x) + 0.5) * float(uw) / float(width) - 0.5, 0.0, float(uw - 1u));
	float fy = clamp((float(y) + 0.5) * float(uh) / float(height) - 0.5, 0.0, float(uh - 1u));
	uint x0 = uint(fx), y0 = uint(fy);
	uint x1 = min(x0 + 1u, uw - 1u), y1 = min(y0 + 1u, uh - 1u);
	float ax = fx - float(x0), ay = fy - float(y0);
	vec4 c00 = ui_unpack(overlay[y0 * ostride + x0]), c10 = ui_unpack(overlay[y0 * ostride + x1]);
	vec4 c01 = ui_unpack(overlay[y1 * ostride + x0]), c11 = ui_unpack(overlay[y1 * ostride + x1]);
	float w00 = (1.0 - ax) * (1.0 - ay), w10 = ax * (1.0 - ay), w01 = (1.0 - ax) * ay, w11 = ax * ay;
	if (!blend) return ui_pack(c00 * w00 + c10 * w10 + c01 * w01 + c11 * w11);
	float a = c00.a * w00 + c10.a * w10 + c01.a * w01 + c11.a * w11;
	if (a < 0.5) return 0u;
	vec3 rgb = (c00.rgb * (c00.a * w00) + c10.rgb * (c10.a * w10) + c01.rgb * (c01.a * w01) + c11.rgb * (c11.a * w11)) / a;
	return ui_pack(vec4(rgb, a));
}
