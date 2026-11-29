//! The console's users (spec 5.1): who is in front, who is signed in, which profiles exist.
//!
//! The user service is initialised on first use and never terminated. Its library has to be **linked**
//! (`-lSceUserService`): loaded at run time it froze the reference's host.

use std::path::Path;

use crate::error::Result;
use crate::hid::NO_USER;
use crate::sys;

/// Where the console keeps one folder per profile, named by the user id in 8 hex digits.
pub const HOME: &str = "/user/home";

fn is_user(id: u32) -> bool {
	id != 0 && id != NO_USER
}

/// The profile in front on the console (whoever the TV shows), `None` while it waits at sign-in.
pub fn foreground() -> Result<Option<u32>> {
	let id = sys::foreground_user()?;
	Ok(is_user(id).then_some(id))
}

/// The users signed in right now (the console keeps at most four sessions).
pub fn signed_in() -> Result<Vec<u32>> {
	let list = sys::login_users()?;
	Ok(list
		.iter()
		.map(|&id| id as u32)
		.filter(|&id| is_user(id))
		.collect())
}

/// Whether `user` is signed in right now.
pub fn is_signed_in(user: u32) -> Result<bool> {
	Ok(signed_in()?.contains(&user))
}

/// A user's name as the console shows it.
pub fn name(user: u32) -> Result<String> {
	sys::user_name(user)
}

/// The user id a profile folder's name stands for: exactly 8 hex digits, and not one of the two "no user" values.
pub fn id_from_folder(name: &str) -> Option<u32> {
	if name.len() != 8 || !name.bytes().all(|b| b.is_ascii_hexdigit()) {
		return None;
	}
	u32::from_str_radix(name, 16).ok().filter(|&id| is_user(id))
}

/// Every profile whose folder is in `home`, sorted by id.
pub fn profiles_in(home: &Path) -> std::io::Result<Vec<u32>> {
	let mut ids: Vec<u32> = std::fs::read_dir(home)?
		.filter_map(|entry| entry.ok())
		.filter_map(|entry| id_from_folder(entry.file_name().to_str()?))
		.collect();
	ids.sort_unstable();
	ids.dedup();
	Ok(ids)
}

/// Every profile on the console, signed in or not. Empty when [`HOME`] cannot be read.
pub fn profiles() -> Vec<u32> {
	profiles_in(Path::new(HOME)).unwrap_or_default()
}

/// Whom a device is made for when nobody chose: the profile in front, else the first profile on the console.
pub fn default_user() -> Option<u32> {
	foreground()
		.ok()
		.flatten()
		.or_else(|| profiles().first().copied())
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::error::Error;

	#[test]
	fn folder_names() {
		assert_eq!(id_from_folder("1a2b3c4d"), Some(0x1A2B_3C4D));
		assert_eq!(id_from_folder("1A2B3C4D"), Some(0x1A2B_3C4D));
		assert_eq!(id_from_folder("00000001"), Some(1));
		assert_eq!(id_from_folder("00000000"), None);
		assert_eq!(id_from_folder("ffffffff"), None);
		assert_eq!(id_from_folder("1a2b3c4"), None);
		assert_eq!(id_from_folder("1a2b3c4d5"), None);
		assert_eq!(id_from_folder("+a2b3c4d"), None);
		assert_eq!(id_from_folder("."), None);
		assert_eq!(id_from_folder("zzzzzzzz"), None);
	}

	#[test]
	fn profiles_from_a_home_folder() {
		let home = std::env::temp_dir().join(format!("ps5-input-home-{}", std::process::id()));
		let _ = std::fs::remove_dir_all(&home);
		for folder in ["2b000002", "1a000001", "00000000", "notauser", "1A000001x"] {
			std::fs::create_dir_all(home.join(folder)).unwrap();
		}
		assert_eq!(profiles_in(&home).unwrap(), [0x1A00_0001, 0x2B00_0002]);
		std::fs::remove_dir_all(&home).unwrap();
		assert!(profiles_in(&home).is_err());
	}

	#[test]
	fn no_console_here() {
		if cfg!(not(target_os = "freebsd")) {
			assert_eq!(foreground().unwrap_err(), Error::NotPs5);
			assert_eq!(signed_in().unwrap_err(), Error::NotPs5);
			assert_eq!(name(1).unwrap_err(), Error::NotPs5);
			assert_eq!(default_user(), None);
		}
	}
}
