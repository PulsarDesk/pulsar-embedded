//! A ready-made [`MediaSink`]: bounded queues a decoder thread (or the C API) polls.

use std::collections::VecDeque;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use crate::types::{AudioFrame, ClientEvent, MediaSink, VideoFrame};

struct Queues {
	video: VecDeque<VideoFrame>,
	audio: VecDeque<AudioFrame>,
	events: VecDeque<ClientEvent>,
	/// The video queue overflowed since the last [`MediaQueue::take_overflow`].
	overflow: bool,
	/// After an overflow: frames are thrown away until a keyframe (what was dropped broke the
	/// reference chain).
	skipping: bool,
	ended: bool,
}

struct Shared {
	q: Mutex<Queues>,
	video_cv: Condvar,
	audio_cv: Condvar,
	video_cap: usize,
	audio_cap: usize,
}

/// The engine side: give it to [`crate::Client::connect`].
pub struct ChannelSink {
	shared: Arc<Shared>,
}

/// The app side: poll it from the decoder / audio / UI threads. Cloneable.
#[derive(Clone)]
pub struct MediaQueue {
	shared: Arc<Shared>,
}

/// Most events kept (rumble and the like are state: old ones are dropped first).
const EVENT_CAP: usize = 256;

impl ChannelSink {
	/// A sink holding at most `video_frames` access units and `audio_packets` audio packets.
	/// When the video queue is full it is emptied and [`MediaQueue::take_overflow`] reports it
	/// (the app then calls [`crate::Client::request_keyframe`]); a full audio queue drops the
	/// oldest packet.
	pub fn new(video_frames: usize, audio_packets: usize) -> (ChannelSink, MediaQueue) {
		let shared = Arc::new(Shared {
			q: Mutex::new(Queues {
				video: VecDeque::new(),
				audio: VecDeque::new(),
				events: VecDeque::new(),
				overflow: false,
				skipping: false,
				ended: false,
			}),
			video_cv: Condvar::new(),
			audio_cv: Condvar::new(),
			video_cap: video_frames.max(1),
			audio_cap: audio_packets.max(1),
		});
		(ChannelSink { shared: shared.clone() }, MediaQueue { shared })
	}
}

impl MediaSink for ChannelSink {
	fn video(&mut self, frame: VideoFrame) {
		let mut q = self.shared.q.lock().unwrap();
		if q.video.len() >= self.shared.video_cap {
			// The consumer is not keeping up. Dropping single frames would break the
			// reference chain anyway: drop them all and resume at the next keyframe.
			q.video.clear();
			q.overflow = true;
			q.skipping = true;
		}
		if q.skipping {
			if !frame.keyframe {
				return;
			}
			q.skipping = false;
		}
		q.video.push_back(frame);
		drop(q);
		self.shared.video_cv.notify_one();
	}

	fn audio(&mut self, frame: AudioFrame) {
		let mut q = self.shared.q.lock().unwrap();
		if q.audio.len() >= self.shared.audio_cap {
			q.audio.pop_front();
		}
		q.audio.push_back(frame);
		drop(q);
		self.shared.audio_cv.notify_one();
	}

	fn event(&mut self, event: ClientEvent) {
		let mut q = self.shared.q.lock().unwrap();
		if matches!(event, ClientEvent::Ended(_)) {
			q.ended = true;
		}
		if q.events.len() >= EVENT_CAP {
			q.events.pop_front();
		}
		q.events.push_back(event);
		drop(q);
		// Wake blocked polls so they see the end.
		self.shared.video_cv.notify_all();
		self.shared.audio_cv.notify_all();
	}
}

impl MediaQueue {
	/// The next access unit, waiting up to `wait` for one. `None` = none in time (or the
	/// session ended and the queue is empty).
	pub fn pop_video(&self, wait: Duration) -> Option<VideoFrame> {
		let deadline = Instant::now() + wait;
		let mut q = self.shared.q.lock().unwrap();
		loop {
			if let Some(f) = q.video.pop_front() {
				return Some(f);
			}
			let left = deadline.saturating_duration_since(Instant::now());
			if left.is_zero() || q.ended {
				return None;
			}
			q = self.shared.video_cv.wait_timeout(q, left).unwrap().0;
		}
	}

	/// Put an access unit back at the front (a caller whose buffer was too small).
	pub fn unpop_video(&self, frame: VideoFrame) {
		self.shared.q.lock().unwrap().video.push_front(frame);
	}

	/// The next audio packet, waiting up to `wait` for one.
	pub fn pop_audio(&self, wait: Duration) -> Option<AudioFrame> {
		let deadline = Instant::now() + wait;
		let mut q = self.shared.q.lock().unwrap();
		loop {
			if let Some(f) = q.audio.pop_front() {
				return Some(f);
			}
			let left = deadline.saturating_duration_since(Instant::now());
			if left.is_zero() || q.ended {
				return None;
			}
			q = self.shared.audio_cv.wait_timeout(q, left).unwrap().0;
		}
	}

	/// Put an audio packet back at the front.
	pub fn unpop_audio(&self, frame: AudioFrame) {
		self.shared.q.lock().unwrap().audio.push_front(frame);
	}

	/// The next event, if any (never blocks).
	pub fn pop_event(&self) -> Option<ClientEvent> {
		self.shared.q.lock().unwrap().events.pop_front()
	}

	/// `true` once after the video queue overflowed: the frames in it were dropped and nothing
	/// is queued again before a keyframe. Ask the host for one
	/// ([`crate::Client::request_keyframe`]).
	pub fn take_overflow(&self) -> bool {
		std::mem::take(&mut self.shared.q.lock().unwrap().overflow)
	}

	/// Queue depths `(video, audio)`.
	pub fn len(&self) -> (usize, usize) {
		let q = self.shared.q.lock().unwrap();
		(q.video.len(), q.audio.len())
	}

	/// Whether the session has ended (queued media may still be popped).
	pub fn ended(&self) -> bool {
		self.shared.q.lock().unwrap().ended
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::types::EndReason;
	use pulsar_rtp::Codec;

	fn frame(ts: u32, keyframe: bool) -> VideoFrame {
		VideoFrame {
			data: vec![1, 2, 3],
			codec: Codec::H264,
			rtp_ts: ts,
			keyframe,
			recovery_point: false,
			discontinuity: false,
			delivered_at: Instant::now(),
		}
	}

	#[test]
	fn frames_come_out_in_order_and_polls_time_out() {
		let (mut sink, q) = ChannelSink::new(8, 8);
		assert!(q.pop_video(Duration::from_millis(5)).is_none());
		sink.video(frame(1, true));
		sink.video(frame(2, false));
		assert_eq!(q.pop_video(Duration::ZERO).unwrap().rtp_ts, 1);
		let f = q.pop_video(Duration::ZERO).unwrap();
		q.unpop_video(f);
		assert_eq!(q.pop_video(Duration::ZERO).unwrap().rtp_ts, 2);
		assert_eq!(q.len(), (0, 0));
	}

	#[test]
	fn an_overflow_drops_to_the_next_keyframe() {
		let (mut sink, q) = ChannelSink::new(2, 8);
		sink.video(frame(1, true));
		sink.video(frame(2, false));
		sink.video(frame(3, false)); // overflows: 1 and 2 are dropped, 3 is not a keyframe
		sink.video(frame(4, false));
		assert!(q.take_overflow());
		assert!(!q.take_overflow(), "reported once");
		assert!(q.pop_video(Duration::ZERO).is_none());
		sink.video(frame(5, true));
		sink.video(frame(6, false));
		assert_eq!(q.pop_video(Duration::ZERO).unwrap().rtp_ts, 5);
		assert_eq!(q.pop_video(Duration::ZERO).unwrap().rtp_ts, 6);
	}

	#[test]
	fn the_end_wakes_a_blocked_poll() {
		let (mut sink, q) = ChannelSink::new(2, 2);
		let q2 = q.clone();
		let t = std::thread::spawn(move || q2.pop_video(Duration::from_secs(10)));
		std::thread::sleep(Duration::from_millis(30));
		sink.event(ClientEvent::Ended(EndReason::HostBye));
		assert!(t.join().unwrap().is_none());
		assert!(q.ended());
		assert_eq!(q.pop_event(), Some(ClientEvent::Ended(EndReason::HostBye)));
	}
}
