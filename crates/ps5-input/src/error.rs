//! The crate's error type.

use std::fmt;

/// What can go wrong when talking to the console.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
	/// Built for another OS: there is no console to talk to.
	NotPs5,
	/// A libc call failed (`open`, `ioctl`, ...), with its `errno`.
	Os { call: &'static str, errno: i32 },
	/// A Sony library call answered with an error code (`0x8096_0101`, ...).
	Sce { call: &'static str, code: u32 },
	/// A library function could not be found (this firmware lacks it, or the module did not load).
	Unresolved { symbol: &'static str },
	/// Nobody is signed in: there is no user to make a device for.
	NoUser,
	/// The caller passed something the console cannot take.
	Invalid(&'static str),
}

pub type Result<T> = std::result::Result<T, Error>;

impl fmt::Display for Error {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		match self {
			Self::NotPs5 => f.write_str("not a PS5"),
			Self::Os { call, errno } => write!(f, "{call} failed (errno {errno})"),
			Self::Sce { call, code } => write!(f, "{call} answered {code:#010x}"),
			Self::Unresolved { symbol } => write!(f, "{symbol} is not available on this console"),
			Self::NoUser => f.write_str("nobody is signed in on the console"),
			Self::Invalid(what) => write!(f, "invalid argument: {what}"),
		}
	}
}

impl std::error::Error for Error {}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn messages() {
		assert_eq!(Error::NotPs5.to_string(), "not a PS5");
		assert_eq!(
			Error::Sce {
				call: "sceMbusInit",
				code: 0x809B_0005
			}
			.to_string(),
			"sceMbusInit answered 0x809b0005"
		);
		assert_eq!(
			Error::Os {
				call: "ioctl",
				errno: 22
			}
			.to_string(),
			"ioctl failed (errno 22)"
		);
	}
}
