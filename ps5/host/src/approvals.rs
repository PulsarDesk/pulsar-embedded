//! Devices waiting for the person at the console (Allow / Deny, or to pair): one prompt at a time, oldest first.
//!
//! Each request has an id and an answer goes to that id only, so a request that arrives or leaves just before a
//! button press never gets the answer meant for another one. At most 2 requests per source and 4 in all are taken
//! within 30 s; devices the host knows have a total of their own. A denied request, or one whose client left, keeps
//! its place until then, so asking again and again does not bring up more prompts. One over the limit is not shown:
//! its client can still type the password.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use tokio::sync::oneshot;

const WINDOW: Duration = Duration::from_secs(30);
const SOURCE_MAX: usize = 2;
const TOTAL_MAX: usize = 4;
/// Longest device name shown (a client chooses its name).
const NAME_MAX: usize = 48;

/// What the prompt shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Shown {
	pub id: u32,
	pub peer: String,
	/// It asks to pair, not to connect.
	pub pair: bool,
}

struct Place<S> {
	id: u32,
	source: S,
	known: bool,
	at: Instant,
}

/// `S`: whom a request counts against; `A`: the answer.
pub struct Queue<S, A> {
	last_id: u32,
	waiting: VecDeque<(Shown, oneshot::Sender<A>)>,
	places: Vec<Place<S>>,
}

impl<S, A> Default for Queue<S, A> {
	fn default() -> Self {
		Queue { last_id: 0, waiting: VecDeque::new(), places: Vec::new() }
	}
}

impl<S: PartialEq, A> Queue<S, A> {
	/// Takes a request; the answer comes on the channel (closed: refused). `None`: too many of them.
	/// [`Queue::remove`] must follow.
	pub fn add(&mut self, source: S, known: bool, peer: String, pair: bool, now: Instant) -> Option<(u32, oneshot::Receiver<A>)> {
		self.places.retain(|p| now.saturating_duration_since(p.at) < WINDOW);
		let same = self.places.iter().filter(|p| p.source == source).count();
		let total = self.places.iter().filter(|p| p.known == known).count();
		if same >= SOURCE_MAX || total >= TOTAL_MAX {
			return None;
		}
		self.last_id = self.last_id.wrapping_add(1);
		let id = self.last_id;
		self.places.push(Place { id, source, known, at: now });
		let (tx, rx) = oneshot::channel();
		self.waiting.push_back((Shown { id, peer, pair }, tx));
		Some((id, rx))
	}

	/// The request to show.
	pub fn front(&self) -> Option<&Shown> {
		self.waiting.front().map(|(s, _)| s)
	}

	/// The answer to request `id`. Ignored (false) unless that is the one shown. `allow`: its place is free again.
	pub fn answer(&mut self, id: u32, answer: A, allow: bool) -> bool {
		if self.front().is_none_or(|s| s.id != id) {
			return false;
		}
		let Some((_, tx)) = self.waiting.pop_front() else { return false };
		if allow {
			self.places.retain(|p| p.id != id);
		}
		tx.send(answer).is_ok()
	}

	/// The request is over (its client left, typed the password, or waited too long).
	pub fn remove(&mut self, id: u32) {
		self.waiting.retain(|(s, _)| s.id != id);
	}

	/// The host stops: every open request is refused. Ids and places go on.
	pub fn clear(&mut self) {
		self.waiting.clear();
	}
}

/// A device's name for the prompt: no control or text-direction characters, not endless.
pub fn clean_name(name: &str) -> String {
	let hidden = |c: char| c.is_control() || matches!(c, '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{2069}' | '\u{feff}' | '\u{061c}');
	name.chars().filter(|c| !hidden(*c)).take(NAME_MAX).collect::<String>().trim().to_string()
}

#[cfg(test)]
mod tests {
	use super::*;

	fn add(q: &mut Queue<u32, bool>, source: u32, now: Instant) -> Option<(u32, oneshot::Receiver<bool>)> {
		q.add(source, false, format!("device {source}"), false, now)
	}

	#[test]
	fn an_answer_goes_to_the_request_it_was_given_for() {
		let (mut q, t) = (Queue::default(), Instant::now());
		let (a, mut rx_a) = add(&mut q, 1, t).unwrap();
		let (b, mut rx_b) = add(&mut q, 2, t).unwrap();
		assert_eq!(q.front().unwrap().peer, "device 1", "a newer one does not replace it");
		assert!(!q.answer(b, true, true), "not on screen");
		// The first leaves just before the press.
		q.remove(a);
		assert_eq!(q.front().unwrap().id, b);
		assert!(!q.answer(a, true, true));
		assert!(rx_a.try_recv().is_err() && rx_b.try_recv().is_err());
		assert!(q.answer(b, true, true));
		assert_eq!(rx_b.try_recv(), Ok(true));
		assert!(q.front().is_none());
	}

	#[test]
	fn stopping_refuses_all_and_ids_are_never_used_again() {
		let (mut q, t) = (Queue::default(), Instant::now());
		let (a, mut rx) = add(&mut q, 1, t).unwrap();
		q.clear();
		assert_eq!(rx.try_recv(), Err(oneshot::error::TryRecvError::Closed));
		let (b, _rx) = add(&mut q, 1, t).unwrap();
		assert_ne!(a, b);
		assert!(!q.answer(a, true, true));
	}

	#[test]
	fn requests_are_limited_per_source_and_in_all() {
		let (mut q, t) = (Queue::default(), Instant::now());
		let (a, _rx) = add(&mut q, 1, t).unwrap();
		assert!(add(&mut q, 1, t).is_some());
		assert!(q.answer(a, false, false));
		assert!(add(&mut q, 1, t).is_none(), "a denied one keeps its place");
		assert!(add(&mut q, 2, t).is_some() && add(&mut q, 3, t).is_some());
		assert!(add(&mut q, 4, t).is_none());
		let known = q.add(9, true, "laptop".into(), false, t);
		assert!(known.is_some(), "strangers do not use up a known device's places");
		assert!(add(&mut q, 4, t + WINDOW).is_some());
	}

	#[test]
	fn an_allowed_request_frees_its_place() {
		let (mut q, t) = (Queue::default(), Instant::now());
		for _ in 0..10 {
			let (id, _rx) = add(&mut q, 1, t).unwrap();
			q.answer(id, true, true);
		}
	}

	#[test]
	fn names_cannot_hide_or_reorder_text() {
		assert_eq!(clean_name(" Lap\u{202e}top\n\u{200b} "), "Laptop");
		assert_eq!(clean_name(&"x".repeat(500)).len(), NAME_MAX);
		assert_eq!(clean_name("Oturma Odası"), "Oturma Odası");
	}
}
