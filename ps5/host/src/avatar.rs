//! The pictures hosts send of themselves (`DataMsg::Avatar`: a small PNG or JPEG, the desktop app's identity
//! picture), kept per device under `<dir>/avatars/` and made square RGBA for the home screen's cards.

use std::path::{Path, PathBuf};

use pulsar_console_ui::Avatar;

/// The edge the cards draw them at (84 px), with a little room.
pub const EDGE: u32 = 96;
/// A picture bigger than this is no avatar.
const MAX_BYTES: usize = 64 * 1024;

/// The file of a device's picture (its ID without spaces, or its address with `:` made safe).
fn file(dir: &Path, id: &str) -> PathBuf {
	let name: String = id.chars().filter(|c| !c.is_whitespace()).map(|c| if c.is_ascii_alphanumeric() || c == '.' || c == '-' { c } else { '_' }).collect();
	dir.join("avatars").join(format!("{name}.img"))
}

/// The key a device's picture is kept under: its ID without spaces.
pub fn key(id: &str) -> String {
	id.chars().filter(|c| !c.is_whitespace()).collect()
}

/// Every picture kept, as (device, picture).
pub fn load_all(dir: &Path) -> Vec<(String, Avatar)> {
	let Ok(entries) = std::fs::read_dir(dir.join("avatars")) else { return Vec::new() };
	entries
		.flatten()
		.filter_map(|e| {
			let name = e.file_name().to_string_lossy().strip_suffix(".img")?.to_string();
			let bytes = std::fs::read(e.path()).ok()?;
			Some((name, decode(&bytes)?))
		})
		.collect()
}

/// A picture a host sent: kept on disk and returned for the cards; `None` when it is not a picture.
pub fn store(dir: &Path, id: &str, bytes: &[u8]) -> Option<Avatar> {
	let avatar = decode(bytes)?;
	let path = file(dir, id);
	let _ = std::fs::create_dir_all(path.parent()?);
	let _ = std::fs::write(&path, bytes);
	Some(avatar)
}

/// PNG or JPEG to a square [`EDGE`] px RGBA picture (centre-cropped, box-filtered).
pub fn decode(bytes: &[u8]) -> Option<Avatar> {
	if bytes.len() > MAX_BYTES {
		return None;
	}
	decode_picture(bytes)
}

/// [`decode`] without the size limit of what a host may send (the console's own profile picture).
pub fn decode_picture(bytes: &[u8]) -> Option<Avatar> {
	let (w, h, rgba) = if bytes.starts_with(b"\x89PNG") { png_rgba(bytes)? } else { jpeg_rgba(bytes)? };
	Some(Avatar::new(EDGE, square(w, h, &rgba, EDGE)))
}

/// A picture made small enough for another device's lists (96 px JPEG, at most 14 KB, as the desktop app sends).
pub fn for_peers(bytes: &[u8]) -> Option<Vec<u8>> {
	let a = decode_picture(bytes)?;
	let rgb: Vec<u8> = a.rgba.chunks_exact(4).flat_map(|p| [p[0], p[1], p[2]]).collect();
	for quality in [85u8, 70, 55, 40] {
		let mut jpeg = Vec::new();
		jpeg_encoder::Encoder::new(&mut jpeg, quality).encode(&rgb, EDGE as u16, EDGE as u16, jpeg_encoder::ColorType::Rgb).ok()?;
		if jpeg.len() <= 14_000 {
			return Some(jpeg);
		}
	}
	None
}

/// A game's cover (16:9, [`COVER_W`] x [`COVER_H`]) from the image a host sent: a `data:` URL holding a PNG or
/// JPEG (the desktop app's covers and screen thumbnails). An http URL or anything else: `None` (the tile shows the
/// game's initials).
pub fn cover_from_url(url: &str) -> Option<pulsar_console_ui::Picture> {
	let rest = url.strip_prefix("data:")?;
	let (meta, data) = rest.split_once(',')?;
	if !meta.ends_with(";base64") || data.len() > MAX_COVER_URL {
		return None;
	}
	cover(&base64(data)?)
}

/// The cover the game tiles draw (and what a picture is made into for them).
pub const COVER_W: u32 = 384;
pub const COVER_H: u32 = 216;
/// A larger image is not decoded (a cover the size of a screen shot is still far below this).
const MAX_COVER_URL: usize = 4 << 20;

/// PNG or JPEG to a [`COVER_W`] x [`COVER_H`] picture: the picture fills it (centre-cropped, box-filtered).
pub fn cover(bytes: &[u8]) -> Option<pulsar_console_ui::Picture> {
	let (w, h, rgba) = if bytes.starts_with(b"\x89PNG") { png_rgba(bytes)? } else { jpeg_rgba(bytes)? };
	Some(pulsar_console_ui::Picture::new(COVER_W, COVER_H, fill(w, h, &rgba, COVER_W as usize, COVER_H as usize)))
}

/// The centre part of a `w` x `h` picture with the shape of `tw` x `th`, box-filtered to that size.
fn fill(w: usize, h: usize, rgba: &[u8], tw: usize, th: usize) -> Vec<u8> {
	// The largest crop of the target's shape.
	let (cw, ch) = if w * th > h * tw { ((h * tw / th).max(1), h.max(1)) } else { (w.max(1), (w * th / tw).max(1)) };
	let (x0, y0) = ((w - cw) / 2, (h - ch) / 2);
	let mut out = vec![0u8; tw * th * 4];
	for ty in 0..th {
		let (a, b) = (ty * ch / th, ((ty + 1) * ch / th).max(ty * ch / th + 1));
		for tx in 0..tw {
			let (c, d) = (tx * cw / tw, ((tx + 1) * cw / tw).max(tx * cw / tw + 1));
			let mut sum = [0u32; 4];
			let mut n = 0;
			for y in a..b.min(ch) {
				for x in c..d.min(cw) {
					let o = ((y0 + y) * w + x0 + x) * 4;
					for k in 0..4 {
						sum[k] += rgba[o + k] as u32;
					}
					n += 1;
				}
			}
			let o = (ty * tw + tx) * 4;
			for k in 0..4 {
				out[o + k] = (sum[k] / n.max(1)) as u8;
			}
		}
	}
	out
}

/// Standard base64 (padding and line breaks allowed); `None` on anything else.
fn base64(text: &str) -> Option<Vec<u8>> {
	let mut out = Vec::with_capacity(text.len() * 3 / 4);
	let (mut acc, mut bits) = (0u32, 0u32);
	for c in text.bytes() {
		let v = match c {
			b'A'..=b'Z' => c - b'A',
			b'a'..=b'z' => c - b'a' + 26,
			b'0'..=b'9' => c - b'0' + 52,
			b'+' | b'-' => 62,
			b'/' | b'_' => 63,
			b'=' | b'\r' | b'\n' | b' ' => continue,
			_ => return None,
		} as u32;
		acc = (acc << 6) | v;
		bits += 6;
		if bits >= 8 {
			bits -= 8;
			out.push((acc >> bits) as u8);
		}
	}
	Some(out)
}

fn png_rgba(bytes: &[u8]) -> Option<(usize, usize, Vec<u8>)> {
	let mut decoder = png::Decoder::new(std::io::Cursor::new(bytes));
	decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
	let mut reader = decoder.read_info().ok()?;
	let mut buf = vec![0; reader.output_buffer_size()?];
	let info = reader.next_frame(&mut buf).ok()?;
	let (w, h) = (info.width as usize, info.height as usize);
	let channels = match info.color_type {
		png::ColorType::Rgb => 3,
		png::ColorType::Rgba => 4,
		png::ColorType::Grayscale => 1,
		png::ColorType::GrayscaleAlpha => 2,
		png::ColorType::Indexed => return None,
	};
	let mut out = Vec::with_capacity(w * h * 4);
	for p in buf[..w * h * channels].chunks_exact(channels) {
		out.extend_from_slice(&match channels {
			4 => [p[0], p[1], p[2], p[3]],
			3 => [p[0], p[1], p[2], 255],
			2 => [p[0], p[0], p[0], p[1]],
			_ => [p[0], p[0], p[0], 255],
		});
	}
	Some((w, h, out))
}

fn jpeg_rgba(bytes: &[u8]) -> Option<(usize, usize, Vec<u8>)> {
	let mut decoder = jpeg_decoder::Decoder::new(bytes);
	let pixels = decoder.decode().ok()?;
	let info = decoder.info()?;
	let (w, h) = (info.width as usize, info.height as usize);
	let mut out = Vec::with_capacity(w * h * 4);
	match info.pixel_format {
		jpeg_decoder::PixelFormat::RGB24 => pixels.chunks_exact(3).for_each(|p| out.extend_from_slice(&[p[0], p[1], p[2], 255])),
		jpeg_decoder::PixelFormat::L8 => pixels.iter().for_each(|v| out.extend_from_slice(&[*v, *v, *v, 255])),
		_ => return None,
	}
	(out.len() == w * h * 4).then_some((w, h, out))
}

/// The centre square of a `w` x `h` picture, box-filtered to `edge` x `edge`.
fn square(w: usize, h: usize, rgba: &[u8], edge: u32) -> Vec<u8> {
	let side = w.min(h).max(1);
	let (x0, y0) = ((w - side) / 2, (h - side) / 2);
	let e = edge as usize;
	let mut out = vec![0u8; e * e * 4];
	for ty in 0..e {
		let (a, b) = (ty * side / e, ((ty + 1) * side / e).max(ty * side / e + 1));
		for tx in 0..e {
			let (c, d) = (tx * side / e, ((tx + 1) * side / e).max(tx * side / e + 1));
			let mut sum = [0u32; 4];
			let mut n = 0;
			for y in a..b.min(side) {
				for x in c..d.min(side) {
					let o = ((y0 + y) * w + x0 + x) * 4;
					for k in 0..4 {
						sum[k] += rgba[o + k] as u32;
					}
					n += 1;
				}
			}
			let o = (ty * e + tx) * 4;
			for k in 0..4 {
				out[o + k] = (sum[k] / n.max(1)) as u8;
			}
		}
	}
	out
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn a_data_url_becomes_a_16_9_cover() {
		// A 4 x 4 PNG, left half red, right half blue: the cover is its middle band, the same halves.
		let mut bytes = Vec::new();
		{
			let mut enc = png::Encoder::new(&mut bytes, 4, 4);
			enc.set_color(png::ColorType::Rgb);
			enc.set_depth(png::BitDepth::Eight);
			let mut w = enc.write_header().unwrap();
			let row = [255u8, 0, 0, 255, 0, 0, 0, 0, 255, 0, 0, 255];
			w.write_image_data(&[row, row, row, row].concat()).unwrap();
		}
		const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
		let mut text = String::new();
		for chunk in bytes.chunks(3) {
			let n = chunk.iter().enumerate().fold(0u32, |a, (i, b)| a | (*b as u32) << (16 - 8 * i));
			for k in 0..4 {
				text.push(if k <= chunk.len() { B64[(n >> (18 - 6 * k) & 63) as usize] as char } else { '=' });
			}
		}
		let c = cover_from_url(&format!("data:image/png;base64,{text}")).expect("a cover");
		assert_eq!((c.w, c.h), (COVER_W, COVER_H));
		assert_eq!(&c.rgba[..4], &[255, 0, 0, 255], "left red");
		let last = c.rgba.len() - 4;
		assert_eq!(&c.rgba[last..], &[0, 0, 255, 255], "right blue");
		assert!(cover_from_url("https://example.com/a.png").is_none());
		assert!(cover_from_url("").is_none());
		assert!(cover_from_url("data:image/png;base64,@@@").is_none());
	}

	#[test]
	fn a_png_becomes_a_square_picture_and_is_kept() {
		// A 4 x 2 red / blue PNG: the centre square is the middle two columns.
		let mut bytes = Vec::new();
		{
			let mut enc = png::Encoder::new(&mut bytes, 4, 2);
			enc.set_color(png::ColorType::Rgb);
			enc.set_depth(png::BitDepth::Eight);
			let mut w = enc.write_header().unwrap();
			let row = [255u8, 0, 0, 255, 0, 0, 0, 0, 255, 0, 0, 255];
			w.write_image_data(&[row, row].concat()).unwrap();
		}
		let a = decode(&bytes).expect("a picture");
		assert_eq!(a.size, EDGE);
		assert_eq!(&a.rgba[..4], &[255, 0, 0, 255], "left half red");
		assert_eq!(&a.rgba[(EDGE as usize - 1) * 4..EDGE as usize * 4], &[0, 0, 255, 255], "right half blue");
		let dir = std::env::temp_dir().join(format!("pulsar-avatar-test-{}", std::process::id()));
		assert!(store(&dir, "381 927 460", &bytes).is_some());
		let all = load_all(&dir);
		assert_eq!(all.len(), 1);
		assert_eq!(all[0].0, "381927460");
		assert_eq!(all[0].1, a);
		let _ = std::fs::remove_dir_all(&dir);
		assert!(decode(b"not a picture").is_none());
	}

	#[test]
	fn a_big_profile_picture_goes_out_small() {
		// 512 x 512 noise: the worst case for JPEG.
		let mut bytes = Vec::new();
		{
			let mut enc = png::Encoder::new(&mut bytes, 512, 512);
			enc.set_color(png::ColorType::Rgba);
			enc.set_depth(png::BitDepth::Eight);
			let mut w = enc.write_header().unwrap();
			let data: Vec<u8> = (0..512u32 * 512 * 4).map(|i| (i.wrapping_mul(2654435761) >> 13) as u8).collect();
			w.write_image_data(&data).unwrap();
		}
		let small = for_peers(&bytes).expect("small enough");
		assert!(small.len() <= 14_000, "{} bytes", small.len());
		assert!(decode(&small).is_some(), "and readable as a picture again");
	}
}
