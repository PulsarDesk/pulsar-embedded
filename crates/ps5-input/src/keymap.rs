//! Key codes: Linux evdev (what Pulsar's `InputEvent::Key` carries) → USB HID keyboard usages (what the console's
//! keyboard takes), and characters → the key that types them on a US layout.

/// The bits of the keyboard's modifier byte (HID order).
pub mod modifier {
	pub const LEFT_CTRL: u8 = 0x01;
	pub const LEFT_SHIFT: u8 = 0x02;
	pub const LEFT_ALT: u8 = 0x04;
	pub const LEFT_GUI: u8 = 0x08;
	pub const RIGHT_CTRL: u8 = 0x10;
	pub const RIGHT_SHIFT: u8 = 0x20;
	pub const RIGHT_ALT: u8 = 0x40;
	pub const RIGHT_GUI: u8 = 0x80;
}

/// What a key is to the console's keyboard.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
	/// An ordinary key: its usage on the HID keyboard page (0x07).
	Usage(u8),
	/// One of the eight modifier keys: its bit in the modifier byte.
	Modifier(u8),
}

/// A few usages the rest of the crate names.
pub mod usage {
	pub const ENTER: u8 = 0x28;
	pub const ESCAPE: u8 = 0x29;
	pub const PRINT_SCREEN: u8 = 0x46;
	pub const PAUSE: u8 = 0x48;
	pub const RIGHT: u8 = 0x4F;
	pub const LEFT: u8 = 0x50;
	pub const DOWN: u8 = 0x51;
	pub const UP: u8 = 0x52;
}

/// Whether a key opens one of the console's own menus (Print Screen: the Create menu, Pause: the control center).
/// A host that keeps PS and Create from a guest's controller will want to keep these from a guest's keyboard too.
pub const fn opens_console_menu(usage: u8) -> bool {
	usage == usage::PRINT_SCREEN || usage == usage::PAUSE
}

/// The key for a Linux evdev code (`KEY_*`), by position on a US keyboard. `None` for codes that are no keyboard
/// key (mouse buttons, media keys).
pub const fn evdev_to_hid(code: u32) -> Option<Key> {
	use modifier::*;
	let usage: u8 = match code {
		1 => 0x29,                         // Esc
		2..=10 => 0x1E + (code - 2) as u8, // 1..9
		11 => 0x27,                        // 0
		12 => 0x2D,                        // -
		13 => 0x2E,                        // =
		14 => 0x2A,                        // Backspace
		15 => 0x2B,                        // Tab
		16 => 0x14,                        // Q
		17 => 0x1A,                        // W
		18 => 0x08,                        // E
		19 => 0x15,                        // R
		20 => 0x17,                        // T
		21 => 0x1C,                        // Y
		22 => 0x18,                        // U
		23 => 0x0C,                        // I
		24 => 0x12,                        // O
		25 => 0x13,                        // P
		26 => 0x2F,                        // [
		27 => 0x30,                        // ]
		28 => 0x28,                        // Enter
		29 => return Some(Key::Modifier(LEFT_CTRL)),
		30 => 0x04, // A
		31 => 0x16, // S
		32 => 0x07, // D
		33 => 0x09, // F
		34 => 0x0A, // G
		35 => 0x0B, // H
		36 => 0x0D, // J
		37 => 0x0E, // K
		38 => 0x0F, // L
		39 => 0x33, // ;
		40 => 0x34, // '
		41 => 0x35, // `
		42 => return Some(Key::Modifier(LEFT_SHIFT)),
		43 => 0x31, // backslash
		44 => 0x1D, // Z
		45 => 0x1B, // X
		46 => 0x06, // C
		47 => 0x19, // V
		48 => 0x05, // B
		49 => 0x11, // N
		50 => 0x10, // M
		51 => 0x36, // ,
		52 => 0x37, // .
		53 => 0x38, // /
		54 => return Some(Key::Modifier(RIGHT_SHIFT)),
		55 => 0x55, // keypad *
		56 => return Some(Key::Modifier(LEFT_ALT)),
		57 => 0x2C,                          // Space
		58 => 0x39,                          // Caps Lock
		59..=68 => 0x3A + (code - 59) as u8, // F1..F10
		69 => 0x53,                          // Num Lock
		70 => 0x47,                          // Scroll Lock
		71 => 0x5F,                          // keypad 7
		72 => 0x60,                          // keypad 8
		73 => 0x61,                          // keypad 9
		74 => 0x56,                          // keypad -
		75 => 0x5C,                          // keypad 4
		76 => 0x5D,                          // keypad 5
		77 => 0x5E,                          // keypad 6
		78 => 0x57,                          // keypad +
		79 => 0x59,                          // keypad 1
		80 => 0x5A,                          // keypad 2
		81 => 0x5B,                          // keypad 3
		82 => 0x62,                          // keypad 0
		83 => 0x63,                          // keypad .
		86 => 0x64,                          // the ISO key next to left Shift
		87 => 0x44,                          // F11
		88 => 0x45,                          // F12
		89 => 0x87,                          // JIS Ro (International1)
		92 => 0x8A,                          // Henkan (International4)
		93 => 0x88,                          // Katakana/Hiragana (International2)
		94 => 0x8B,                          // Muhenkan (International5)
		95 => 0x8C,                          // JIS keypad comma (International6)
		96 => 0x58,                          // keypad Enter
		97 => return Some(Key::Modifier(RIGHT_CTRL)),
		98 => 0x54, // keypad /
		99 => 0x46, // Print Screen
		100 => return Some(Key::Modifier(RIGHT_ALT)),
		102 => 0x4A, // Home
		103 => 0x52, // Up
		104 => 0x4B, // Page Up
		105 => 0x50, // Left
		106 => 0x4F, // Right
		107 => 0x4D, // End
		108 => 0x51, // Down
		109 => 0x4E, // Page Down
		110 => 0x49, // Insert
		111 => 0x4C, // Delete
		117 => 0x67, // keypad =
		119 => 0x48, // Pause
		121 => 0x85, // keypad comma
		122 => 0x90, // Hangul / Kana (Lang1)
		123 => 0x91, // Hanja / Eisu (Lang2)
		124 => 0x89, // Yen (International3)
		125 => return Some(Key::Modifier(LEFT_GUI)),
		126 => return Some(Key::Modifier(RIGHT_GUI)),
		127 => 0x65,                            // Menu
		183..=194 => 0x68 + (code - 183) as u8, // F13..F24
		_ => return None,
	};
	Some(Key::Usage(usage))
}

/// The key that types `c` on a US keyboard, and whether Shift is held with it. Printable ASCII and the control
/// characters that have a key (Enter, Tab, Backspace, Esc, Delete); `None` for everything else.
///
/// The console's own keyboard layout setting decides what a position types, so this is only right while that
/// setting is a US layout.
pub const fn char_to_key(c: char) -> Option<(u8, bool)> {
	let key = match c {
		'a'..='z' => (0x04 + (c as u8 - b'a'), false),
		'A'..='Z' => (0x04 + (c as u8 - b'A'), true),
		'1'..='9' => (0x1E + (c as u8 - b'1'), false),
		'0' => (0x27, false),
		'\n' | '\r' => (0x28, false),
		'\u{1b}' => (0x29, false),
		'\u{8}' => (0x2A, false),
		'\t' => (0x2B, false),
		' ' => (0x2C, false),
		'\u{7f}' => (0x4C, false),
		'!' => (0x1E, true),
		'@' => (0x1F, true),
		'#' => (0x20, true),
		'$' => (0x21, true),
		'%' => (0x22, true),
		'^' => (0x23, true),
		'&' => (0x24, true),
		'*' => (0x25, true),
		'(' => (0x26, true),
		')' => (0x27, true),
		'-' => (0x2D, false),
		'_' => (0x2D, true),
		'=' => (0x2E, false),
		'+' => (0x2E, true),
		'[' => (0x2F, false),
		'{' => (0x2F, true),
		']' => (0x30, false),
		'}' => (0x30, true),
		'\\' => (0x31, false),
		'|' => (0x31, true),
		';' => (0x33, false),
		':' => (0x33, true),
		'\'' => (0x34, false),
		'"' => (0x34, true),
		'`' => (0x35, false),
		'~' => (0x35, true),
		',' => (0x36, false),
		'<' => (0x36, true),
		'.' => (0x37, false),
		'>' => (0x37, true),
		'/' => (0x38, false),
		'?' => (0x38, true),
		_ => return None,
	};
	Some(key)
}

#[cfg(test)]
mod tests {
	use super::*;

	/// Every evdev code a Pulsar client can send (pulsar-core's `CLIENT_KEYS`, copied so the base crate's tests
	/// need no dependency; the `pulsar` feature's tests go through the real list).
	const CLIENT_KEYS: &[u16] = &[
		1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25,
		26, 27, 28, 29, 30, 31, 32, 33, 34, 35, 36, 37, 38, 39, 40, 41, 42, 43, 44, 45, 46, 47, 48,
		49, 50, 51, 52, 53, 54, 55, 56, 57, 58, 59, 60, 61, 62, 63, 64, 65, 66, 67, 68, 69, 70, 71,
		72, 73, 74, 75, 76, 77, 78, 79, 80, 81, 82, 83, 86, 87, 88, 89, 92, 93, 94, 95, 96, 97, 98,
		99, 100, 102, 103, 104, 105, 106, 107, 108, 109, 110, 111, 117, 119, 121, 122, 123, 124,
		125, 126, 127, 183, 184, 185, 186, 187, 188, 189, 190, 191, 192, 193, 194,
	];

	#[test]
	fn every_client_key_has_a_place() {
		for &code in CLIENT_KEYS {
			assert!(evdev_to_hid(code as u32).is_some(), "evdev {code}");
		}
	}

	#[test]
	fn no_two_client_keys_share_a_usage() {
		let mut seen = [false; 256];
		let mut modifiers = 0u8;
		for &code in CLIENT_KEYS {
			match evdev_to_hid(code as u32).unwrap() {
				Key::Usage(usage) => {
					assert!(
						usage >= 0x04,
						"evdev {code}: usages below 4 are error codes"
					);
					assert!(
						!seen[usage as usize],
						"evdev {code}: usage {usage:#04x} twice"
					);
					seen[usage as usize] = true;
				}
				Key::Modifier(bit) => {
					assert_eq!(bit.count_ones(), 1);
					assert_eq!(modifiers & bit, 0, "evdev {code}: modifier bit twice");
					modifiers |= bit;
				}
			}
		}
		assert_eq!(modifiers, 0xFF, "all eight modifier keys");
	}

	#[test]
	fn known_keys() {
		assert_eq!(evdev_to_hid(30), Some(Key::Usage(0x04))); // A
		assert_eq!(evdev_to_hid(44), Some(Key::Usage(0x1D))); // Z
		assert_eq!(evdev_to_hid(2), Some(Key::Usage(0x1E))); // 1
		assert_eq!(evdev_to_hid(10), Some(Key::Usage(0x26))); // 9
		assert_eq!(evdev_to_hid(11), Some(Key::Usage(0x27))); // 0
		assert_eq!(evdev_to_hid(28), Some(Key::Usage(usage::ENTER)));
		assert_eq!(evdev_to_hid(1), Some(Key::Usage(usage::ESCAPE)));
		assert_eq!(evdev_to_hid(57), Some(Key::Usage(0x2C))); // Space
		assert_eq!(evdev_to_hid(59), Some(Key::Usage(0x3A))); // F1
		assert_eq!(evdev_to_hid(68), Some(Key::Usage(0x43))); // F10
		assert_eq!(evdev_to_hid(88), Some(Key::Usage(0x45))); // F12
		assert_eq!(evdev_to_hid(183), Some(Key::Usage(0x68))); // F13
		assert_eq!(evdev_to_hid(194), Some(Key::Usage(0x73))); // F24
		assert_eq!(evdev_to_hid(103), Some(Key::Usage(usage::UP)));
		assert_eq!(evdev_to_hid(108), Some(Key::Usage(usage::DOWN)));
		assert_eq!(evdev_to_hid(105), Some(Key::Usage(usage::LEFT)));
		assert_eq!(evdev_to_hid(106), Some(Key::Usage(usage::RIGHT)));
		assert_eq!(evdev_to_hid(99), Some(Key::Usage(usage::PRINT_SCREEN)));
		assert_eq!(evdev_to_hid(119), Some(Key::Usage(usage::PAUSE)));
		assert_eq!(evdev_to_hid(29), Some(Key::Modifier(modifier::LEFT_CTRL)));
		assert_eq!(evdev_to_hid(42), Some(Key::Modifier(modifier::LEFT_SHIFT)));
		assert_eq!(evdev_to_hid(56), Some(Key::Modifier(modifier::LEFT_ALT)));
		assert_eq!(evdev_to_hid(125), Some(Key::Modifier(modifier::LEFT_GUI)));
		assert_eq!(evdev_to_hid(97), Some(Key::Modifier(modifier::RIGHT_CTRL)));
		assert_eq!(evdev_to_hid(54), Some(Key::Modifier(modifier::RIGHT_SHIFT)));
		assert_eq!(evdev_to_hid(100), Some(Key::Modifier(modifier::RIGHT_ALT)));
		assert_eq!(evdev_to_hid(126), Some(Key::Modifier(modifier::RIGHT_GUI)));
	}

	#[test]
	fn not_keyboard_keys() {
		for code in [0u32, 84, 85, 0x110, 0x111, 113, 114, 115, 240, 1000] {
			assert_eq!(evdev_to_hid(code), None, "evdev {code}");
		}
	}

	#[test]
	fn characters() {
		assert_eq!(char_to_key('a'), Some((0x04, false)));
		assert_eq!(char_to_key('Z'), Some((0x1D, true)));
		assert_eq!(char_to_key('5'), Some((0x22, false)));
		assert_eq!(char_to_key('%'), Some((0x22, true)));
		assert_eq!(char_to_key('0'), Some((0x27, false)));
		assert_eq!(char_to_key(')'), Some((0x27, true)));
		assert_eq!(char_to_key(' '), Some((0x2C, false)));
		assert_eq!(char_to_key('\n'), Some((usage::ENTER, false)));
		assert_eq!(char_to_key('?'), Some((0x38, true)));
		assert_eq!(char_to_key('é'), None);
		assert_eq!(char_to_key('€'), None);
		// Every printable ASCII character has a key.
		for c in ' '..='~' {
			assert!(char_to_key(c).is_some(), "{c:?}");
		}
	}

	#[test]
	fn characters_agree_with_the_key_table() {
		// The unshifted character of each US key, typed back, lands on the same usage.
		let rows: &[(u32, &str)] = &[
			(2, "1234567890-="),
			(16, "qwertyuiop[]"),
			(30, "asdfghjkl;'`"),
			(43, "\\zxcvbnm,./"),
		];
		for &(first, keys) in rows {
			for (i, c) in keys.chars().enumerate() {
				let Some(Key::Usage(usage)) = evdev_to_hid(first + i as u32) else {
					panic!("evdev {}", first + i as u32)
				};
				assert_eq!(char_to_key(c), Some((usage, false)), "{c:?}");
			}
		}
	}

	#[test]
	fn menu_keys() {
		assert!(opens_console_menu(usage::PRINT_SCREEN));
		assert!(opens_console_menu(usage::PAUSE));
		assert!(!opens_console_menu(usage::ESCAPE));
	}
}
