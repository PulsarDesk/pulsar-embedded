# Pulsar session protocol — what a host and a client must do on the wire

Written 2026-11-28 from the code of `pulsar-core` (main `11a886e`), `pulsar-desktop` (main `c33786f`),
`pulsar-mobile` (main `5494f92`), `pulsar-proto` (`dcd0ee8`). Citations are `repo/path:line` at those
commits. "Host" = the side that is controlled and streams; "client" = the side that connects, shows the
picture and sends input. Where the desktop and the mobile app differ, both are given.

The portable engines in `crates/` implement this document: `pulsar-rtp` (sections 6–7),
`pulsar-host-engine` (the host column), `pulsar-client-engine` (the client column). Section 15 lists the
backend traits a PS5 host supplies; sections 16–17 are the checklists; section 18 lists what could not be
settled from code; section 19 lists what the engines needed from `pulsar-core` and did not find public.

Abbreviations: **core** = `pulsar-core/crates/pulsar-core/src`, **desk** = `pulsar-desktop/src-tauri/src`,
**cap** = `pulsar-desktop/crates/pulsar-capture/src`, **render** = `pulsar-desktop/crates/pulsar-render/src`,
**mob** = `pulsar-mobile/mobile/src`.

## 1. Layers

| Layer | Encoding | Defined in |
| --- | --- | --- |
| Relay / peer transport (register, rendezvous, punch, `PeerMsg::Data`) | bincode, positional; `PROTOCOL_VERSION` 5 | `pulsar-proto/src/lib.rs:46` |
| Session = one end-to-end encrypted datagram channel between two nodes | ChaCha20-Poly1305 over an X25519 key (+ ephemeral DH when both send one) | core/crypto.rs, core/connection/session.rs:191-241 |
| Session payloads: control messages | one JSON object per datagram (`serde_json` of the private enum `Msg`) | core/service.rs:46-102, 122-128 |
| Session payloads: media | one binary datagram `[tag][body]`, tags 0x01–0x07 | core/service/media.rs:16-18, 63-68 |

Everything in this document below the transport is **one datagram = one message**, unreliable and
unordered (UDP underneath). There are no sequence numbers at the session level other than the crypto
sequence with a sliding anti-replay window (core/connection/session.rs:205-224). A JSON message starts
with `{` or `"` (0x7B / 0x22); a media tag is 0x01–0x07, so the two never collide (media.rs:8-13).

An engine does not implement the transport: `pulsar_core::Node` does (sections 2–3). It must not
re-implement the JSON `Msg` enum either — the enum is private; the public helpers of
`pulsar_core::service` produce and recognise every message (section 19 lists the gaps).

## 2. Node: bind, register, discovery

1. **Bind** `Node::bind_with_identity_creds(local, relay, mode, name, identity, creds)`
   (core/connection/node.rs:140-205): one UDP socket (4 MiB buffers asked for), the receive loop and the
   path watchdog start. `local` is `0.0.0.0:<port>`; the desktop uses `Config::node_port`, else the port it
   bound last, else 0 (desk/host.rs:706-726); default node port for typed-IP connects is 21118
   (`pulsar-proto/src/lib.rs:57`).
2. **Identity** = 32 raw X25519 secret bytes in a file, `Identity::load_or_create(path)`
   (core/crypto.rs:138-157). The relay maps public key → 9-digit ID, so a persisted identity keeps the ID
   across restarts — until the relay itself restarts (it keeps the map in memory).
3. **Relay address**: `Config::relay` is `host[:port]`; port 21116 is implied
   (core/config.rs:16, `pulsar-proto/src/lib.rs:52`); the apps resolve DNS preferring IPv4
   (desk/util.rs:175-192, mob/net.rs:41-63).
4. **Register** `node.register()` (node.rs:398-489): returns the `DeviceId` (100 000 000–999 999 999,
   `pulsar-proto/src/lib.rs:62-69`). It starts the 10 s relay heartbeat (core/connection.rs:58); the relay
   forgets a silent device after 30 s. Errors that need the user: `RelayAuthRequired { password, totp }`,
   `RelayAuthFailed`, `IncompatibleVersion` (core/connection.rs:62-96). After a success
   `node.issued_relay_key()` may hold an access key to persist in `Config::relay_keys`
   (node.rs:223-228, config.rs:333-351).
5. **ID rotation / version error**: `node.id_changed_handle()` fires when a re-registration returned a
   different ID (relay restart); `node.version_error_handle()` fires when the relay rejects this protocol
   version after a redeploy (node.rs:348-360). The desktop re-advertises the ID / goes offline
   (desk/host.rs:3246-3309).
6. **LAN discovery** (optional): `Discovery::start(name, node_port, pubkey, id)` — a multicast beacon on
   239.255.71.21:21117 (core/discovery.rs:29-30, 150-157); `set_id` after registration. The apps pause
   the beacon while unattended access is on (`set_paused`, discovery.rs:213-216; desk/host.rs:3339-3351).
   Beacon contents are unverified hints (discovery.rs:100-123).
7. The desktop starts serving **before** `register()` returns so LAN / typed-IP connects work while the
   relay is down (desk/host.rs:878, 3181-3191).

## 3. Opening a session

Client: `node.connect_pinned(id, pinned_key)` (relay rendezvous, hole punch for 1.2 s, then relay with
background punching; core/connection.rs:49-54, node.rs:506) or `node.connect_direct(addr, key)` for a
typed `ip[:port]` (node.rs:662). Both give a `Session`. `session.transport()` is the connect-time path,
`session.live_transport()` the current one (session.rs:89-104); `session.rate_cap_kbps()` is the relay's
per-session forwarding cap, meaningful only while relayed (session.rs:55-57). `session.peer_pubkey()` is
the peer's static key for TOFU pinning (session.rs:124-133); a pinned key that no longer matches fails the
connect with `ConnError::IdentityChanged` (connection.rs:74-80).

Host: `node.next_incoming()` yields each accepted transport session (node.rs:782-784). Nothing has been
authenticated yet at this point.

## 4. Authentication (first exchange on every session)

Messages (core/service.rs:46-102): client → host `Auth(String)` (legacy / the empty probe),
`AuthPake(Offer)`, `AuthPakeConfirm(Confirm)`, `Totp(String)`; host → client `Ok`, `Denied`,
`NeedPassword`, `NeedTotp(bool)`, `AuthPakeReply(Reply)`.

### 4.1 Client

1. First message: `service::send_auth(session, password)` (core/service/auth.rs:177-179). An empty
   password sends `Auth("")` — "I have no password, ask your user" (auth.rs:29-33). A non-empty password
   is **never sent**: it starts SPAKE2 (`AuthPake`), and only when the host advertised `CAP_PAKE` in its
   handshake; otherwise `ConnError::PeerOutdated` (auth.rs:34-38).
2. Then loop on `service::recv_host_auth(session)` (auth.rs:157-173), which answers the host's
   `AuthPakeReply` itself: `HostAuth::Ok` → accepted; `Denied` / `Gone` → refused, stop at once;
   `NeedPassword` → prompt, then `send_auth(session, typed)` again; `NeedTotp(retry)` → prompt for the
   6-digit code, `send_totp` (auth.rs:182-184); `Other` (anything else) → keep waiting.
3. Timeouts: the desktop bounds the whole exchange to 40 s and re-sends its probe every 800 ms (up to 12
   times) until the host answers, every 3 s while a prompt is open (desk/auth.rs:765-775, 829-851;
   desk/play.rs:308-325). The mobile client sends once and waits 30 s per verdict, 60 s per prompt
   (mob/client.rs:71-78, 949-987).
4. PAKE (core/service/pake.rs): the offer carries two SPAKE2 `A` messages from the typed text — slot 0
   normalised as a one-time password (`norm_otp`: dashes dropped, lowercase; pake.rs:42-47), slot 1
   exact (the connect password) (pake.rs:112-131). The host replies with a `B` message and an HMAC per
   credential it has; the client confirms the slot whose host MAC verifies. Both MACs cover the session's
   channel binding, so a relay in the middle fails (pake.rs:1-24, 93-105).

### 4.2 Host

Read the first message with `service::recv_auth(session)` → `AuthAttempt` (auth.rs:112-119). The desktop
waits 60 s for it, then drops the session silently (desk/host.rs:942-950). Then, in the desktop's order
(desk/pairing.rs:160-172, desk/host.rs:991-1128):

| Gate | Condition | Action |
| --- | --- | --- |
| Open | `Config::unattended_access` | accept; the attempt's content is ignored. **No password and no approval** (desk/pairing.rs:161-162; mobile: mob/host.rs:627-638, 703-709) |
| PreAuth | a live session from the same static key, or one authenticated within 90 s (ends when the access settings change or the host's user disconnects the device); or an expected reverse connect | accept (desk/auth.rs:246-265, 291-305) |
| Paired | the peer's static key is in the paired-devices list, and its post-quantum identity is the one bound there (none yet: bound now) | accept (desk/pairing.rs:229-244) |
| Locked | 5 wrong attempts from this peer within 600 s → locked for 300 s | `Denied` (desk/auth.rs:45-49, 127-148) |
| Challenge | otherwise | below |

Challenge: `attempt.verify(session, otp, connect_password)` (auth.rs:82-99) returns
`Credential::OneTime` (the client proved the current one-time password — the host must then consume and
rotate it atomically), `Credential::Fixed` (the persistent `Config::connect_password`) or `None`. For a
PAKE attempt `verify` sends the reply and waits up to 20 s for the confirmation (pake.rs:37). A proven
credential → accept. Otherwise send `NeedPassword` (`service::need_password`, auth.rs:216-218) and race
(desk/auth.rs:502-662): the operator's Allow / Deny, further client attempts read with
`recv_client_auth` (auth.rs:134-142; a correct one accepts, a wrong non-empty one counts toward the
lockout and gets `NeedPassword` again, an empty probe gets `NeedPassword` again and is not counted), an
idle limit of 60 s and a total limit of 120 s → `Denied`. A host with no operator UI runs the same race
with only the password able to win (desk/auth.rs:393-398). The mobile host does **not** read further
attempts after `NeedPassword`: only its operator's Allow lets the client in, within 30 s
(mob/host.rs:391-439).

One-time password: `service::gen_password()` — 8 characters from `abcdefghjkmnpqrstuvwxyz23456789`
shown as `xxxx-xxxx` (core/service.rs:108-120); generated when going online unless unattended, rotated
on every successful use (desk/commands.rs:303-328), compared ignoring case and dashes. 20 wrong guesses
host-wide force a rotation (desk/auth.rs:59, 167-196).

Guess limits of the PS5 host (`pulsar-host-engine` `throttle.rs`): every password or 2FA guess is charged
before it is checked and given back when it was right. 5 wrong ones per source (relay ID, IPv4 address, IPv6
/64, or the key of a known device) → 300 s lockout. All strangers together share 20 wrong guesses at the
connect password and 10 at the 2FA code, plus one per 5 minutes (2FA: one per hour after 20 wrong ones within a
day); over that a guess is answered like a wrong
one, and the one-time password still works. Paired devices and those in `known_clients.json` (clients that
proved the connect password or a 2FA code; it grants no access) have budgets of their own.

A client without control (let in to watch, or its controls are blocked) keeps the stream, the game list and
chat. Its files, clipboard and launches are refused, like its input, and pairing asks the person at the host.
A block set by hand on a paired device is stored in `paired_devices.json` and holds for all its sessions,
however they were let in, until it is lifted or the pairing is removed at the host; `Unpair` does not lift it.

2FA: when `Config::totp_secret` is set and the session came in by password, unattended or pairing (not
by the operator's Allow, not by PreAuth) the host requires a TOTP code before accepting
(desk/pairing.rs:198-203): refuse if `!session.peer_supports_totp()`; send `NeedTotp(false)`; read with
`recv_totp` (auth.rs:206-213); check with `pulsar_core::totp::code_valid_now` (core/totp.rs:16-35: RFC
6238, SHA-1, 30 s, 6 digits, ±1 step); wrong → `NeedTotp(true)`, 5 wrong or 90 s → `Denied`
(desk/auth.rs:866-917). The PS5 host takes each code once: a used one is answered like a wrong one.

Verdict: `service::accept(session)` = `Ok` (auth.rs:221-223) or `service::reject(session)` = `Denied`
(auth.rs:226-228). `Denied` must be the final word: clients stop on it. After `Ok` the host enters the
serve loop, which answers a late `Auth("")` (a lost `Ok`) with `Ok` again (core/service/host.rs:275-277).

## 5. The serve loop (host) and the control messages

Host: `service::serve_with(session, games, on_launch, on_stream, on_input, DataHandlers)`
(core/service/host.rs:182-359) owns the session's receive side until it ends. What it does per inbound
datagram:

| Inbound | Host action | Cite |
| --- | --- | --- |
| nothing for 6 s (`PEER_TIMEOUT`) | the loop returns — client is gone | core/service.rs:43, host.rs:207-210 |
| `Ping` | reply `Pong`; refreshes the 6 s timer (so does every inbound datagram) | host.rs:267-270 |
| `Bye` | the loop returns at once | host.rs:271 |
| `Auth("")` | reply `Ok` (lost verdict) | host.rs:275-277 |
| `QueryStreamCaps` | reply `StreamCaps(data.stream_caps())` — every time it is asked | host.rs:281-285 |
| `ListGames` / `Launch(id)` | reply `Games(games())` / call `on_launch`, reply `Ok` | host.rs:278-280, 289-292 |
| `QueryWindows` | reply `Windows(list)` | host.rs:286-288 |
| `StartStream(StreamReq)` | `on_stream(req, peer_addr)`, then reply `Ok` (clients do not wait for it) | host.rs:293-299 |
| `Input(InputEvent)` | `on_input(ev)`, no reply | host.rs:301 |
| `Data(DataMsg)` | per variant: `MediaNack` → `on_nack`; `MediaRfi` → `on_rfi` (or `on_nack([0])` when the handler is `None`); `Stats(json)` → `on_stats(ClientStats)`; `ProbeReq` → the loop itself sends the probe trains (at most one per 10 s); the rest to the side-channel handlers | host.rs:302-355, 114-152 |
| first byte `0x06` (`TAG_DS5`) | `on_ds5_media(bytes)` (DualSense pad microphone) | host.rs:262-265 |
| anything it cannot decode | ignored | host.rs:356 |

Outbound from the host: anything queued on `DataHandlers::outbound` goes out as `Data(msg)`
(host.rs:236-239); media goes out through a cloned `SessionSender` (`session.sender()`,
session.rs:63-68) from other tasks.

Client side equivalents (core/service/client.rs): `send_keepalive` = `Ping` (:185), `is_pong` (:220),
`is_bye` (:228), `decode_data` (:235), `request_stream` (:166), `send_input` / `send_input_via`
(:171, :179), `send_data` / `send_data_via` (:206, :214), `send_bye` / `send_bye_via` (:192, :201),
`query_stream_caps` (:36), `run_probe` (:76).

### 5.1 Keepalive, RTT, liveness

- The client sends `Ping` at uneven 350–650 ms gaps (`adapt::pong::ping_gap_ms`, core/adapt/pong.rs:54-57)
  whether or not the last one was answered; the first at once (desk/play/hold.rs:275, 1330-1334;
  mob/client.rs:1890-1892). `Pong` carries no id: `PongMatcher::on_pong` matches it to a ping
  (pong.rs:59-120).
- The host must answer every `Ping` and must hear *something* every 6 s.
- Client watchdog: the desktop ends the session when both control and media were silent for 5 s, or
  control alone for 15 s (desk/play/hold.rs:121-128, 1472-1480); the mobile client after 8 s without any
  inbound datagram (mob/client.rs:1993). Over a relay `recv()` never returns `None` when the peer
  vanishes, so the watchdog and `Bye` are the only "peer gone" signals.

### 5.2 Bye

Either side: `Msg::Bye`. The client sends it whenever it leaves (desk/play/hold.rs:2077-2086,
mob/client.rs:2733); the host sends it when it kicks a client or goes offline (`send_bye_via`,
desk/host.rs:3078-3091, mob/host.rs:1139-1148). A host that ends because the client timed out sends
nothing.

## 6. Capabilities and the stream request

### 6.1 `StreamCaps` (core/service/wire.rs:162-178)

```json
{"codecs":["h265","h264"],"encoders":["ps5"],"features":["mos","nack","fec","fec_rs","audio_fec","rfi","probe"],"displays":[{"idx":0,"name":"PS5","width":1920,"height":1080,"primary":true,"modes":[],"refresh_hz":60,"hdr":false}]}
```

- `codecs`: wire ids `h264` / `h265` / `av1`, best first. Clients pick their codec from it
  (desk/play.rs:2681-2702; mob/decode_caps `pick_codec`) and a client that gets **no answer refuses to
  stream** (desk/play.rs:337-352, mob/client.rs:1418-1423).
- `encoders`: informational labels (`nvenc`, `software`, …). The desktop caps its fps at 60 when every
  encoder is `"software"` (desk/play.rs:1113-1115) — do not use that label for a hardware encoder.
- `displays`: optional; `refresh_hz` caps the desktop client's automatic fps (desk/play.rs:1096-1108).
- `features` — each string is a promise:

| Feature | The host promises | Cite |
| --- | --- | --- |
| `mos` | media travels inside the session (section 7). **Mandatory**: both clients refuse a host without it | media.rs:24, 33-35; desk/play.rs:373-376; mob/client.rs:1425-1428 |
| `nack` | it retransmits on `MediaNack` and treats `MediaNack([0])` as a keyframe request | media.rs:25; desk/host.rs:2727-2806 |
| `fec` / `fec_rs` | it can send XOR / Reed-Solomon parity when the request asks (`StreamReq::fec` / `fec_rs`). Clients set both request bits without looking at these features | media.rs:157, 466; desk/play.rs:1560-1561 |
| `audio_fec` | audio parity when `StreamReq::audio_fec` | media.rs:962 |
| `rfi` | it acts on `MediaRfi` by reference-frame invalidation and tags the recovery frame (section 9.3) | media.rs:486 |
| `ir` | real periodic intra refresh for `LossRecovery::IntraRefresh` | media.rs:492 |
| `hdr` | real HDR10 for `StreamReq::hdr10`, plus `HdrMeta` | media.rs:500 |
| `probe` | it answers `ProbeReq` (the core serve loop does, on every platform) | media.rs:507; host.rs:323-328 |
| `audio_raw` | L16 audio for `AudioQuality::Raw` | media.rs:511 |
| `pinch`, `pen`, `touch`, `gesture`, `mouse_x` | it injects those input events (section 12); without the feature clients send a mouse / wheel fallback | media.rs:469-482 |
| `ds5` | DualSense passthrough (`Ds5Input`, `Ds5Output`, …) | core/input/ds5/wire.rs:22 |

The desktop host's list: desk/host.rs:178-264. The mobile host's: `mos`, `nack`, `fec`, `fec_rs`,
`mouse_x` (mob/host.rs:1087-1094).

### 6.2 `StreamReq` (wire.rs:249-426) — `StartStream`

Every field after `height` has a serde default, so old peers interoperate. What matters to a host:

| Field | Meaning for the host |
| --- | --- |
| `media_over_session` | must be `true`; the desktop host refuses anything else with a `Stats("!…")` error line and no stream (desk/host/handlers.rs:2471-2476). `port` / `audio_port` are then **not** destinations |
| `codec` | `h264` / `h265` / `av1`. `decode_codecs` (may be empty = unknown) is the set the client can decode: never stream outside it |
| `width`, `height`, `fps` | 0 = host default. The host may grant something else (its display size, its encoder's limits); the client learns the real size from the bitstream. The desktop floors fps at 15 and size at 320 (handlers.rs:1782-1811) |
| `bitrate_kbps` | the **encoder** rate the client's controller wants, already net of the parity share; 0 = host default. Changes arrive as a new full `StreamReq` |
| `audio_port`, `transmit_audio` | audio is wanted iff `audio_port > 0 && transmit_audio` (handlers.rs:1607, 2843). The mobile client sends `audio_port: 1` (mob/client.rs:1699); the desktop a loopback port number |
| `fec`, `fec_rs` | send parity (RS preferred when `fec_rs`); sized by the host (section 8) |
| `audio_fec` | send audio parity (section 7.3) |
| `rfi` | the client reports holes with `MediaRfi` and resumes at the recovery tag: keep a deep reference buffer |
| `loss_recovery` | `normal` / `short_gop` / `intra_refresh` (wire.rs:134-146). A host with on-demand keyframes may absorb it (the desktop's native path does: handlers.rs:2177-2181) |
| `game_mode`, `quality`, `mute_host`, `cursor_external`, `display_idx`, `window_hwnd`, `adapt`, `hdr`, `hdr10`, `yuv444`, `decode_yuv444`, `audio_layout`, `audio_quality`, `encoder` | optional behaviour; a minimal host ignores them (stereo Opus, SDR 4:2:0, cursor in the picture, primary display) |

**Re-requests.** The client sends the full request again whenever something changes: its controller's
bitrate step (every 2 s window at most, plus a fast cut between windows), a recovery flip, a user pick
(desk/play/hold.rs:1344-1371, 1607-1657, 1819-2029; mob/client.rs:2514-2540, 2644). No reply is awaited
and a lost request is not repeated until the next change. Host rules:

- Only `bitrate_kbps` (and/or `loss_recovery`) changed → apply live, **keep the RTP stream continuous**
  (same SSRC, sequence, timestamp base). The desktop does exactly this on its native path
  (`live_change`, handlers.rs:2174-2203). Clients do not reset their repair state for these
  (desk/play/hold.rs:2030-2039).
- Codec / size / fps / display changed → the encoder is rebuilt. Clients detect the new stream from a
  **sequence jump of more than 128** (core/adapt/repair.rs:760-775; the desktop renderer: more than 256,
  render/stream/rtp.rs:69, 429-436), never from the SSRC. A host should therefore start the new stream
  at a sequence number far from the old one, and start it with a keyframe.
- The first frame of every (re)started stream must be a **keyframe with its parameter sets**: both
  clients start in "wait for a keyframe" and do not ask for one at start (render/stream/rtp.rs:620,
  831-834; core/adapt/repair.rs:378-381 counts the start as a request).

After a stream (re)starts the desktop host pushes `DataMsg::Stats(label)` — a free-text encode summary
for the client's stats panel; a label starting with `!` is shown as a stream error
(handlers.rs:3017-3023, 4839, 2474) — and `DataMsg::DisplayRotation(degrees)` (handlers.rs:4873). On
the first request it also pushes `PeerName` and `Avatar` (handlers.rs:2924-2944).

## 7. Media over the session

One session datagram per packet: `[tag][body]` (media.rs:50-55).

| Tag | Body | Direction |
| --- | --- | --- |
| `0x01 TAG_VIDEO` | one video RTP datagram (also every NACK retransmit, byte-identical) | host → client |
| `0x02 TAG_AUDIO` | one audio RTP datagram | host → client |
| `0x03 TAG_FEC` | XOR parity (section 8.1) | host → client |
| `0x04 TAG_FEC_RS` | Reed-Solomon parity shard over video (section 8.2) | host → client |
| `0x05 TAG_PROBE` | bandwidth-probe packet (`adapt::probe::Hdr` + padding) | host → client |
| `0x06 TAG_DS5` | DualSense media (haptics / speaker down, mic up) | both |
| `0x07 TAG_AUDIO_FEC` | Reed-Solomon parity shard over audio | host → client |

`media::parse` rejects other tags and empty bodies (media.rs:63-68). A client ignores tags it does not
handle.

### 7.1 Video RTP (as the desktop host's native path emits it — cap/rtp.rs)

- 12-byte header, `V=2`, no padding, no extension, no CSRC: byte 0 = `0x80` (cap/rtp.rs:500-511).
- **Payload type 96 for every codec** (cap/rtp.rs:77). The desktop host's forwarder drops anything that
  is not RTP v2 / PT 96 (desk/host/handlers.rs:1981); clients do not check the PT or the SSRC
  (render/stream/rtp.rs:653-666).
- **Sequence**: +1 per packet, wraps, random start (cap/rtp.rs:187).
- **SSRC**: random, non-zero, constant per encoder instance (cap/rtp.rs:180-185).
- **Timestamp**: 90 kHz, identical on every packet of an access unit. It is the frame's **capture
  time**: `elapsed_micros_since_stream_start * 9 / 100` (cap/lib.rs:1298), not a frame counter — the
  client's delay-gradient estimator compares timestamp spacing with arrival spacing, and a frame-counter
  clock that runs 4–6 % slow reads as a growing queue (desk/host/capture_clock.rs:1-10). It must
  increase from frame to frame (`FrameClock` only closes a frame on a newer timestamp,
  core/adapt/repair.rs:422-435; the mobile depacketizer drops a packet whose timestamp is up to 10 s
  older than the newest, mob/rtp.rs:171-183).
- **Marker**: set on the last packet of the access unit and only there (cap/rtp.rs:414, 469). It is the
  access-unit boundary; no access-unit delimiter NAL is needed.
- **Max packet**: 1136 bytes including the RTP header (`RTP_MAX_PACKET`, media.rs:47; cap/rtp.rs:95), so
  that the packet's RS parity, sealed and relay-framed in UDP/IPv6, fits a 1280-byte MTU
  (media.rs:37-47).
- **H.264** (RFC 6184, packetization-mode 1): a NAL of ≤ 1124 bytes is the payload as is (single NAL
  packet); a larger one is FU-A — indicator `(hdr & 0xE0) | 28`, FU header `S<<7 | E<<6 | type`, then
  the NAL body without its header byte, ≤ 1122 bytes per fragment (cap/rtp.rs:98-102, 391-429). No
  STAP-A is sent; clients accept it (mob/rtp.rs:232-247, render/stream/rtp.rs:769-807).
- **H.265** (RFC 7798, no DONL): single NAL packet, or FU — payload header = the NAL's two header bytes
  with the type replaced by 49 (`(b0 & 0x81) | 49<<1`, `b1`), FU header `S<<7 | E<<6 | type`, then the
  NAL body without its two header bytes, ≤ 1121 bytes per fragment (cap/rtp.rs:106, 438-484). No AP is
  sent; clients accept it (mob/rtp.rs:407-422).
- **Annex-B splitting**: start codes `00 00 01` and `00 00 00 01`; trailing zero bytes of a NAL are
  trimmed; every NAL becomes its own packet(s) in stream order (cap/rtp.rs:887-921).
- **Parameter sets** travel in-band, as their own single-NAL packets in front of each keyframe (SPS, PPS;
  VPS, SPS, PPS). Clients have no out-of-band copy (desk/native_view/spawn.rs:60-73).
- **Keyframe** as clients detect it: H.264 an access unit containing NAL type 5 or 7; H.265 one
  containing type 16–23 or 32/33 (mob/rtp.rs:1063-1075; desktop: 16–21 or 32–34,
  render/stream/rtp.rs:826-829, 925-930).
- **AV1**: one aggregation-header byte `0x00` (W=0), then LEB128 length + a chunk of the temporal unit
  (cap/rtp.rs:345-380). Not used by the PS5.

### 7.2 Audio RTP (desk/host/handlers/opus_rtp.rs)

- Opus, 48 kHz, stereo, **10 ms per packet** (480 samples; opus_rtp.rs:28-29, 55), restricted low-delay,
  VBR, 128 kbit/s standard (`AudioQuality::Standard`), 320 kbit/s high.
- Header: `V=2`, **payload type 97** (core/audio/settings.rs:67), sequence +1, timestamp +480 per packet
  (48 kHz clock; opus_rtp.rs:182), random start values and SSRC, marker on the first packet only
  (opus_rtp.rs:145, 173-180). One Opus packet per datagram, no padding.
- Payload type 98 = uncompressed L16 big-endian stereo, 5 ms packets, only for `AudioQuality::Raw`
  (settings.rs:65). Clients decode any other payload type as Opus (desk/native_audio.rs:426-439).
- The desktop forwarder passes only RTP v2 with PT 97 or 98 (desk/host/handlers.rs:2111-2118): one
  invalid Opus packet is fatal to some client decoders.
- There is no audio NACK. Clients reorder and conceal with `pulsar_core::audio::AudioRepair`
  (core/audio/repair.rs; mob/client.rs:1834-1880; desk/native_audio.rs:374-421).

### 7.3 Audio FEC

Only when the request has `audio_fec`: `media::AudioFecEncoder::push(rtp)` (media.rs:978-1020) groups
consecutive audio datagrams per SSRC and payload type — 2 Opus packets + 1 parity shard (RS(2+1)), or 4
L16 packets + 2 shards (`audio_fec_shape`, media.rs:965-971) — and returns `[0x07][RS body]` datagrams
with the body of section 8.2. Sent right behind the block's last packet (desk/host/handlers.rs:2130-2134).

## 8. Video FEC

Parity covers the first copies of video RTP datagrams, in sequence order, keyframes included. Parity is
never retransmitted and never covers parity.

### 8.1 v1 — XOR (`TAG_FEC`, for clients with `fec` but not `fec_rs`)

`[0x03][base_seq u16 BE][n u8][len_xor u16 BE][xor bytes]`: the XOR of `n` consecutive packets starting
at `base_seq`, each zero-padded to the longest, plus the XOR of their lengths (media.rs:141-198). One
loss per group is rebuilt. Host: `media::FecEncoder` (media.rs:250-296); group size from the ratio:
`n = clamp(1000 / ratio‰, 5, 32)` (desk/host/handlers.rs:2029).

### 8.2 v2 — Reed-Solomon (`TAG_FEC_RS`)

`[0x04][base_seq u16 BE][k u8][m u8][idx u8][shard_len u16 BE][shard]` — one parity shard per datagram
(media.rs:450-460, 543-554). Data shard `i` of the block is `[len u16 BE][rtp packet base_seq+i][zero
pad]` (shard_len = longest packet + 2); parity is RS(k, m) over GF(2^8)
(`reed_solomon_erasure::galois_8`, media.rs:556-606). Any `m` losses among the `k` packets are rebuilt.
`k ≤ 200` per block (`RS_MAX_DATA`, media.rs:526; a bigger frame is split).

Host: `media::RsFecEncoder::new(ratio).with_parity_credit()` (desk/host/handlers.rs:1868), `push(seq,
rtp)` per packet in send order; it closes a block per frame (timestamp change / marker), lets up to 3
small frames within 25 ms share a block, and with the credit averages the parity of blocks too small for
a whole shard (media.rs:609-812). `flush_pending()` after 25 ms without video so the last frames before
a pause get their parity (handlers.rs:1889, 1896-1902). `set_ratio` applies live.

### 8.3 How the host sizes parity

Desktop (v2 policy, `adapt::fec_policy::FecPolicy`): starts at 15 % when the session is relayed or the
peer address is not a LAN address, else 0 (desk/host.rs:1285-1294; core/adapt/fec_policy.rs:117-125,
321-340). Every client stats window (`ClientStats`, about every 2 s) it calls `on_window(&FecWindow)`
with the client's numbers and its own send counters since the previous stats
(`MediaSendStats`: first-copy video packets / bytes, parity packets / bytes, retransmit bytes;
desk/host.rs:2944-2990). The ratio follows the **pre-repair** loss (unrepaired loss + what NACK and
parity got back): about 2.5 × loss + 5 %, 10–50 %, raised only for loss the host's own rate did not
cause, by at most 10 points per window, lowered after two windows, off on a clean path, and capped so
video + parity + retransmits stay within 10 % of the client's wire target (fec_policy.rs:88-160, 248-262,
370-460).

Mobile host (v1 policy): `fec_policy::parity_ratio(loss, prev, clean_windows)` on the post-repair loss,
10–30 % (mob/host.rs:1098-1115; fec_policy.rs:63-98).

A minimal host may use a fixed ratio (0 on LAN) — clients cope with any ratio, including none.

### 8.4 What the client does and reports

`RepairTracker::on_rs_parity` / `on_xor_parity` (core/adapt/repair.rs:646-680) rebuild what they can and
return the packets to feed as late arrivals. The client deducts the parity share it measures from the
encoder rate it asks for (`update_fec_share`, repair.rs:857-874) and reports per window in `ClientStats`
(wire.rs:439-469): `loss` (post-repair, 0..1), `rtt_ms`, `jitter_ms`, `kbps` (the encoder rate it asks
for), `recovery`, `nack_sent`, `nack_ok`, `fec_ok`, `point` (`"1080p60"`).

## 9. Loss repair

### 9.1 NACK / retransmission

Client → host `DataMsg::MediaNack(Vec<u16>)` (wire.rs:803): video RTP sequence numbers that are missing.
The shared client logic is `adapt::repair::RepairTracker` (core/adapt/repair.rs:532-875): a gap waits out
reordering (1.25 × the measured reorder lateness, 3–25 ms) or, while parity is flowing, the frame's
parity (`2000/fps + 8` ms, 15–50 ms) before it is NACKed; one re-NACK about one RTT later; written off
after the repair window `clamp(median RTT + 2·jitter + 20 ms (+ parity wait), 60, 200)` ms
(repair.rs:39-42, 165-172, 212-239, 803-839). Sequence number 0 is never put in a retransmit list
(mob/client.rs:2228-2240).

Host: keep the last 1024 video datagrams (`NACK_RING`, desk/host/handlers.rs:1773, 1994-1997); on a
NACK de-duplicate the list (cap 1024), skip sequence numbers still queued unsent, and re-send the stored
datagram **unchanged under `TAG_VIDEO`**, ahead of queued video but inside the pacing budget and within
25 % of the wire rate (handlers.rs:2040-2080; pacer.rs:92). Unknown sequence numbers are ignored.

### 9.2 Keyframe request

`DataMsg::MediaNack(vec![0])` — sequence 0 is the sentinel (desk/host.rs:2752-2756; desk/play/hold.rs:1436;
mob/client.rs:2396, 2414). The host forces an IDR on the live encoder (desk/host.rs:2759-2774); it also
passes the list on to the retransmit path, where 0 almost never matches.

Clients pace their requests with `KeyframePacer` (repair.rs:371-406): at least 500 ms apart, doubling to
4 s (1 s on a client that freezes until the keyframe) while requests keep coming within 5 s, and at
least 2 RTT + 100 ms apart. They ask when a hole was written off and no keyframe-free recovery applies,
when the depacketizer dropped a torn frame, or when the decoder reports a failure
(desk/play/hold.rs:1404-1437; mob/client.rs:2386-2416). A host must tolerate repeated requests while a
keyframe is already on its way: on an encoder where a keyframe is expensive, coalesce requests that
arrive before the keyframe they caused has been sent.

### 9.3 Reference-frame invalidation (RFI)

Only when the host advertises `rfi` and the request has `rfi: true` (never for AV1).

- Client → host `DataMsg::MediaRfi { first, last }` (wire.rs:874): the video RTP sequence range
  `first..=last` (wrapping) is missing. It is sent **early** — as soon as the hole has outlasted the
  path's reordering (3–100 ms), while NACK repair is still running (mob/rtp.rs:519-541, 745-790;
  render/stream/rtp.rs:118-126, 509-549).
- Host: map the range to the frames whose packets overlap it (the per-frame send log `(rtp_ts,
  first_seq, last_seq)`, cap/rtp.rs:57-74, 277-292), invalidate those frames as references so the next
  frame is predicted from an older intact one, and **tag that next frame**: prefix its access unit with a
  user-data-unregistered SEI carrying `RFI_RECOVERY_UUID` = ASCII `PULSAR-RFI-RECOV` (media.rs:524).
  Bytes (cap/encode.rs:306-318):
  - H.264: `00 00 00 01 06 05 10 <16 UUID bytes> 80`
  - H.265: `00 00 00 01 4E 01 05 10 <16 UUID bytes> 80`
  Because every NAL is its own packet, the tag is the first RTP packet of the recovery frame, a single
  NAL packet — clients look for exactly that (mob/rtp.rs:559-566; render/stream/rtp.rs:189-205).
- When the host **cannot** heal the loss by invalidation (the frame is out of the reference buffer's
  reach, the encoder has one reference, the codec is H.264 on the PS5) it does nothing: **no keyframe**
  on a `MediaRfi` (cap/encode/encoder.rs:170-205; desk/host.rs:196-204, 2806-2836). The report comes
  before repair; a keyframe per reported hole would be a keyframe storm. The client asks for the
  keyframe itself (section 9.2) when its repair failed and no recovery frame came: after
  `max(150 ms, 1.5·RTT + 50 ms)`, at most 1 s (mob/rtp.rs:546-557, 621-634).
- Client after a hole it gave up on: drop access units until one that carries the tag (or a keyframe)
  arrives whole (`RfiGate`, mob/rtp.rs:585-686). A hole that NACK or FEC filled costs nothing.
- `serve_with` with `DataHandlers::on_rfi = None` turns every `MediaRfi` into a keyframe request
  (host.rs:319-322) — acceptable only for a host that does not advertise `rfi`.

### 9.4 Intra refresh / short GOP

`StreamReq::loss_recovery` asks the encoder to heal by itself. The desktop client asks for
`intra_refresh` only from a host advertising `ir`; the mobile client keeps `normal`. A host with cheap
on-demand recovery may ignore the field.

## 10. Pacing (host)

The desktop host puts every video-path datagram (video, parity, retransmits) through one token bucket
(desk/host/handlers/pacer.rs:1-40): rate = 2 × the expected wire rate (target bitrate × (1 + parity
ratio)), at least 2 Mbit/s and at least 1.25 × the measured intake; bucket depth 16 ms of that rate;
every datagram leaves within 20 ms of being queued (the drain rate rises to meet it, bounded by a cap
learned from lossy windows); anything queued over 250 ms is dropped; retransmits go first but may use at
most 25 % of the wire rate (pacer.rs:46-94). Audio is not paced. Not pacing at all makes a keyframe a
line-rate burst that a thin uplink drops.

## 11. Adaptation — who decides what

The **client** runs `pulsar_core::adapt::Controller` (core/adapt/controller.rs). Inputs: per closed
frame `on_frame(rtp_ts, arrival_ms)` (delay gradient), per Pong `on_rtt`, every 2 s
`tick(&Window::sample(window_ms))` from the `RepairTracker` window, and `poll_fast` between windows
(desk/play/hold.rs:752-754, 851, 1344-1371, 1607-1613; mob/client.rs:2166-2170, 2207, 2514, 2567). Its
`Decision { bitrate, point, recovery }` is actuated by re-sending `StartStream` with the new
`bitrate_kbps` (the encoder rate, net of parity), size / fps, or recovery mode. Ceilings:
`adapt::caps::auto_cap_kbps` (15–150 Mbit/s by pixels, fps, codec, mode; mobile ≤ 50) or the user's pick,
and while relayed `path_cap_kbps` (90 % of the relay's cap) (core/adapt/caps.rs:15-60). Start rate: the
session-start probe × 0.8, else 60 % of the remembered rate for this peer and path class, else the
controller's cautious 4 Mbit/s (controller.rs:226; desk/play.rs:1227-1334; mob/client.rs:1620-1662).

The **host** runs no rate controller. It applies the requested bitrate, sizes the parity from the
client's `ClientStats` (section 8.3), and paces. The messages are `StartStream` (client → host, the
decision) and `Data(Stats(json))` (client → host, the window report, every 2 s).

`ProbeReq { rates_kbps, train_ms }` before the first `StartStream`: the core serve loop answers with
`TAG_PROBE` trains (host.rs:114-152, 323-328); the client measures with `service::run_probe`.

## 12. Input (client → host)

One `Msg::Input(InputEvent)` JSON datagram per event, no acknowledgement, no sequence number, no
redundancy; state-carrying events are repeated by the client instead (core/service/client.rs:171-181).
Variants (wire.rs:25-108), externally tagged JSON, e.g.
`{"Input":{"GamepadSlot":{"slot":0,"kind":"Ds5","target":"auto","state":{"buttons":1,"left_x":0,"left_y":0,"right_x":0,"right_y":0,"left_trigger":0,"right_trigger":0}}}}`:

| Variant | Units | Gate (host feature) |
| --- | --- | --- |
| `Gamepad(GamepadState)` | legacy single pad = slot 0, Xbox | — |
| `GamepadSlot { slot, kind, target, state }` | `slot` 0-based, hosts take 0–3 (desk/host.rs:1953, 1991-1993); `kind` = `Ds3`/`Ds4`/`Ds5`/`Xbox`/`Standard`/`Unknown` (the physical pad); `target` = `auto`/`xbox360`/`ds4` (what to emulate; a host with one pad type ignores it) | — |
| `GamepadDisconnect { slot }` | pad unplugged: neutralise / release that slot | — |
| `PointerMotion { x, y }` | absolute, 0..1 of the streamed picture | — |
| `PointerRelative { dx, dy }` | raw mouse counts | — |
| `PointerButton { button, down }` | 0 left, 1 right, 2 middle, 3 back, 4 forward; ignore unknown ids | 3 / 4 only with `mouse_x` |
| `Scroll { dx, dy }` | browser pixels: 100 = one wheel notch, +dy = down, +dx = right, fractions matter | — |
| `Key { code, down }` | **Linux evdev key code** (the table of codes clients send: core/input/keytables.rs:13-39) | — |
| `Char(char)` | a Unicode character to type as is (printable keys without Ctrl/Alt/Meta) | — |
| `Pinch { phase, scale }` | 0 begin / 1 update / 2 end; cumulative scale | `pinch` |
| `Ds5Input { slot, report }` | raw DualSense USB input report 0x01 without the id, 63 bytes as 126 hex chars | `ds5` |
| `Pen(PenState)` / `Touch(TouchFrame)` | whole-state messages, re-sent every 250 ms, lifted by the host after 1 s of silence (core/input/pen_touch/mod.rs:47-51) | `pen` / `touch` |
| `Gesture { fingers, kind }` | 3 / 4-finger swipe or tap | `gesture` |

`GamepadState` (core/input/types.rs:114-144): `buttons` bit mask — 0 A (cross), 1 B (circle), 2 X
(square), 3 Y (triangle), 4 LB, 5 RB, 6 BACK (create), 7 START (options), 8 GUIDE (PS), 9 L3, 10 R3,
11–14 d-pad up / down / left / right; `left_x`, `left_y`, `right_x`, `right_y` i16, **+Y is up**, −X is
left (types.rs:281-283; desk/controllers.rs:570-572); `left_trigger`, `right_trigger` u8 0–255. There
is no touchpad, gyro or trigger-button bit — those need `Ds5Input`.

Cadence a host can rely on: the desktop client sends a pad's state on change plus a resend of every pad
about once a second (desk/play.rs:1711-1716, 2046-2061); mobile on change plus every 500 ms for 5 s
(mob/pad_feed.rs:51-55, 593-608). **Hosts hold the last state**: there is no staleness timer for pads,
keys or buttons (desk/play.rs:1713-1714). A lost "button up" is healed by the next resend; a lost key
release is not — hosts release everything when the session ends (below). Pointer motion and scroll are
coalesced by clients to about one datagram per 0.8 ms (core/input/coalesce.rs:1-37).

Release: when the session ends (Bye, 6 s timeout, kick) the host releases every held key and button and
neutralises / removes the pads (desk/host.rs:3093-3095; core/input/windows.rs:659-700). The desktop host
drops all input from a view-only session (desk/host.rs:1852-1859).

## 13. Feedback (host → client)

All are `Msg::Data(DataMsg)` datagrams, lossy.

| Message | When | Cite |
| --- | --- | --- |
| `Rumble { slot, large, small }` | once per rumble command of the game for the pad at `slot`; 0–255 heavy / light motor; `0, 0` stops. No refresh; clients play it for up to 30 s | wire.rs:862; desk/host.rs:47-71; desk/controllers.rs:645-651 |
| `Ds5Output { slot, report }` | DualSense output state (the 63 bytes after USB report id 0x02: triggers, lightbar, LEDs, rumble), on change + every 500 ms | wire.rs:891; desk/ds5/host.rs:40-41, 545-561 |
| `Ds5Mic { slot, on }` | a game opened / closed the pad microphone; repeated every 1 s while on | wire.rs:912 |
| `PadUnavailable { slot, reason }` | the host could not create a virtual pad for the slot; tokens `vigem_missing`, `uinput_denied`, `mac_entitlement`, `mac_unsupported`, `unavailable` | wire.rs:964; core/input/types.rs:355-377 |
| `InputUnavailable { reason }` | keyboard / mouse cannot reach the host's desktop; tokens in core/input/permission.rs:43-53 | wire.rs:993 |
| `PointerLock(bool)` | the host's pointer is captured by a game: clients switch to relative motion | wire.rs:885 |
| `CursorPos`, `CursorShape`, `CursorHidden` | only when the request had `cursor_external` **and** the capture has no cursor in it | wire.rs:841-857; desk/host/cursor.rs:8-10 |
| `Stats(label)` | encode summary; `!text` = error line | wire.rs:789 |
| `DisplayRotation(deg)` | once at stream start (0 when the stream is upright) | wire.rs:798 |
| `HdrMeta`, `Displays`, `StreamedDisplay`, `HostPointer`, `AudioApps` | optional | wire.rs:943-1009 |

## 14. Side channels a minimal host may ignore

`serve_with`'s default handlers drop them (host.rs:79-111): clipboard, chat, file transfer
(`FileBegin` / `FileChunk` / `FileEnd` of older versions; newer ones copy files and folders with tag `0x0b`, see
`docs/agents/file-transfer.md` in pulsar-core; the sender may name a target folder the way `FsList` does, "" = the host's
folder for received files), the file browser (`FsList` / `FsGet`), microphone audio
(`Audio` / `AudioEnd`), voice calls (`Call` — a host that never sends `CallSignal::Hello` is never
offered a call; core/call.rs:34-40), pairing (`PairRequest` / `Unpair` — an unanswered request times out
on the client as "unsupported"), `ReverseRequest`, `Avatar` / `PeerName` / `PeerId` / `CursorLabel`
(decoration), `AudioAppMute`, `QueryWindows` (answer with an empty list), games (`ListGames` → empty
list, `Launch` → `Ok`).

## 15. The portable engines — backend interface (final form)

`pulsar-host-engine` (`crates/pulsar-host-engine/src/backend.rs`). The shape of the brief was kept; the
additions are marked.

```rust
pub trait VideoSource: Send + Sync {                    // one per host
	fn caps(&self) -> SourceCaps;
	fn open(&self, p: &VideoParams) -> Result<VideoStream, String>;   // may grant another size / fps
}
pub struct SourceCaps { pub codecs: Vec<CodecCaps>, pub encoder_label: String, pub display_name: String }
// encoder_label: free text for the client's stats panel ("ps5"); never "software" for a hardware encoder
pub struct CodecCaps {                                  // best codec first
	pub codec: pulsar_rtp::Codec,
	pub max_width: u32, pub max_height: u32,
	pub fps: Vec<u32>,                                  // choices, e.g. [60, 30]; 59.94 is written 60
	pub rfi: bool,                                      // invalidate_from() can work for this codec
	pub rfi_max_frames: u32,                            // longest run of lost frames RFI heals (PS5 HEVC: 7)
	pub hdr: bool,
}
pub struct VideoParams {
	pub codec: pulsar_rtp::Codec,
	pub width: u32, pub height: u32, pub fps: u32,
	pub kbps: u32,                                      // average bitrate to start with
	pub max_kbps: u32,                                  // ADDED: the peak the encoder is opened with; the
	                                                    // engine never asks set_bitrate_kbps for more
	pub rfi: bool,                                      // the client will use RFI: open with a deep DPB
	pub hdr: bool,
}
pub struct VideoStream {
	pub actual: VideoParams,
	pub reader: Box<dyn FrameReader>,
	pub control: std::sync::Arc<dyn EncoderControl>,
	pub recovery_tag: RecoveryTag,                      // ADDED: which frame gets the RFI recovery SEI
}
pub enum RecoveryTag {                                  // ADDED
	Engine { after_frames: u32 },                       // the frame read `after_frames` frames after the
	                                                    // accepted invalidate_from (0 = the next one read)
	Backend,                                            // the backend marks it: FrameInfo::recovery
}
pub trait FrameReader: Send {                           // engine's read thread only; drop = close the capture
	/// Blocks up to ~100 ms. Ok(None) = no frame yet.
	fn read(&mut self, out: &mut Vec<u8>) -> Result<Option<FrameInfo>, String>;
}
pub struct FrameInfo {
	pub frame_no: u64,                                  // the encoder's counter (what invalidate_from takes)
	pub capture_micros: u64,                            // host monotonic clock at capture → RTP timestamp
	pub keyframe: bool,
	pub recovery: bool,                                 // ADDED: this frame is the first one encoded after an
	                                                    // accepted invalidate_from (the engine tags it)
}
pub trait EncoderControl: Send + Sync {                 // any thread, while the reader blocks
	fn set_bitrate_kbps(&self, kbps: u32) -> bool;
	fn request_keyframe(&self);
	fn invalidate_from(&self, first_lost_frame_no: u64) -> bool;  // false = not possible
}
pub trait AudioSource: Send + Sync {
	fn open(&self) -> Result<Box<dyn AudioReader>, String>;          // the Opus stream
	fn has_raw(&self) -> bool { false }                 // ADDED (default no): an uncompressed stream exists;
	                                                    // the host then advertises `audio_raw`
	fn open_raw(&self) -> Result<Box<dyn AudioReader>, String> { Err(…) }   // ADDED: L16 packets, 5 ms
	                                                    // (240 samples per channel, big-endian s16, L then R)
}
pub trait AudioReader: Send {
	/// One ready-made packet (Opus: 48 kHz stereo, 10 ms). Blocks up to ~100 ms; Ok(None) = none yet.
	fn read(&mut self, out: &mut Vec<u8>) -> Result<Option<AudioInfo>, String>;
}
pub struct AudioInfo { pub samples: u32 }               // samples per channel in the packet (480; L16: 240)
pub trait InputSink: Send {
	fn handle(&mut self, ev: &pulsar_core::service::InputEvent);
	fn feedback(&mut self) -> Option<Feedback>;         // polled every few ms while a client is connected
	fn release_all(&mut self);                          // client gone / replaced
}
pub enum Feedback {
	Rumble { slot: u8, large: u8, small: u8 },
	Ds5Output { slot: u8, report: Vec<u8> },
	PadUnavailable { slot: u8, reason: String },
	InputUnavailable { reason: String },
	Data(pulsar_core::service::DataMsg),                // anything else, sent as is
}
pub struct Backends {
	pub video: std::sync::Arc<dyn VideoSource>,
	pub audio: Option<std::sync::Arc<dyn AudioSource>>,
	pub input: Box<dyn InputSink>,                      // one per host; input comes from the client that has the stream
	pub input_features: Vec<String>,                    // "mouse_x", "ds5", "touch", … the sink really implements
}
```

Entry points: `Host::start(HostConfig, Backends, EventSink, HostExtras) -> Result<Host, HostError>`
(`Host::id`, `wait_registered`, `one_time_password`, `set_access`, `kick`, `kick_all`, `stop`, `counters`)
and `run(HostConfig, Backends, EventSink)` (never returns while the host runs). `HostConfig` =
pulsar-core's `Config` (its own JSON file: relay, relay keys, network mode, device name, node port,
port mapping, `unattended_access`, `connect_password`, `totp_secret`, `transmit_audio`) + the
identity file + `HostOptions` (LAN discovery, one-time password, `BusyPolicy`, default / maximum
bitrate, default size, pacing, `fec_from_start`). `HostEvent`: `Listening`, `Registered { id }`,
`RegisterFailed`, `OneTimePassword`, `SessionStarted`, `SessionRejected`, `PeerName`,
`StreamStarted`, `StreamStopped`, `SessionEnded`, `Error`. `HostExtras::approver` is the optional
"ask the person at the host" callback (none = only a password or unattended access lets a client
in).

What the engine does with them (and the PS5 encoder facts it respects):

- **Access units**: the reader hands over Annex-B, one access unit per call. The engine caches the
  parameter sets it sees and **prepends them to any keyframe that lacks them** (the PS5 encoder writes
  VPS / SPS / PPS only in front of its first IDR — checked on the sample streams: no AUD, one slice per
  frame, 4-byte start codes, no trailing zeros).
- **Stream start**: the engine calls `request_keyframe()` right after `open` and drops frames until the
  first keyframe, so every stream starts on a keyframe with parameter sets (section 6.2). If none came
  after 500 ms it asks again.
- **Timestamps**: `capture_micros * 9 / 100`, offset so that timestamps keep increasing across encoder
  restarts within a session (section 7.1). The frame is sent as soon as it is read.
- **Keyframe requests** (`MediaNack([0])`): forwarded to `request_keyframe()`, but **coalesced** — one
  request stays pending until a keyframe has been read (or 500 ms), and none within 250 ms of the last
  keyframe sent. The PS5 delivers the IDR 2–3 frames later and HEVC then skips frames.
- **RFI** (`MediaRfi`): the sequence range is mapped to frame numbers through the send log; the engine
  calls `invalidate_from(oldest lost frame_no)` when the codec caps say `rfi`, the stream was opened with
  `rfi`, and the run from the oldest lost frame to the newest frame sent is ≤ `rfi_max_frames`; otherwise
  — and when the backend returns `false` — it does **nothing** (section 9.3: the client asks for the
  keyframe itself). After an accepted call the engine tags one frame with the recovery SEI:
  `RecoveryTag::Engine { after_frames }` → the frame it reads `after_frames` frames after the call (0 =
  the very next frame read); `RecoveryTag::Backend` → the frame the backend marks `FrameInfo::recovery`.
  A report whose frames the pending (or just finished) recovery already does not predict from costs no
  second invalidation; an older loss gets its own; a keyframe read meanwhile cancels the tag.
- **Bitrate**: `StreamReq::bitrate_kbps` → `set_bitrate_kbps(min(kbps, actual.max_kbps))`, live, same
  RTP stream. `max_kbps` at open = the engine's configured ceiling (`HostConfig::max_kbps`), so the
  client's controller can climb without a reopen.
- **Size / fps / codec change** → the reader is dropped, `open` is called again, the new stream starts
  2¹⁴ sequence numbers away with a new SSRC.
- **FEC**: `RsFecEncoder` (or `FecEncoder` for XOR-only clients) sized by `FecPolicy` exactly as the
  desktop host (section 8.3). **Pacing**: the desktop pacer, adapted (section 10). **NACK**: a 1024
  packet ring (section 9.1).
- **Audio**: Opus packets from `open()` are sent as payload type 97; when the client asks for
  `AudioQuality::Raw` and the source `has_raw()`, the L16 packets of `open_raw()` as payload type 98
  (else Opus, as the desktop host falls back). Parity (`TAG_AUDIO_FEC`) when the request has `audio_fec`.
- **Input**: events of the session that has the stream go to `handle`; `feedback` is polled every 5 ms
  while it streams; `release_all` on teardown or takeover.
- **One stream at a time**: see section 18, item 3.

`pulsar-client-engine`: its guarantees to a decoder are in `crates/pulsar-client-engine/README.md`, its
Rust API in `docs/spec/engines-progress.md`, its C API in
`crates/pulsar-client-engine/include/pulsar_client.h`. Two things it does beyond the apps' clients, both
in `pulsar_rtp::VideoReceiver`: the first packets of a stream are held 10 ms so that a first packet
which arrives second is kept (section 18, item 11), and a keyframe is only delivered with its parameter
sets (completed from the last ones seen, or refused and a new keyframe requested).

## 16. Checklist — minimal host

Must:

1. Bind a `Node` with a persisted identity, `register()`, keep the node alive (heartbeat is internal).
2. For each `next_incoming()` session: read the first auth message; accept (`Ok`) or challenge
   (`NeedPassword`) / deny (`Denied`) — never stay silent on an `Auth("")` probe (section 4.2).
3. Run `serve_with` (Ping → Pong, the 6 s timeout, Bye).
4. Answer `QueryStreamCaps` with at least one codec and features containing `mos` (and `nack` — without
   it clients cannot ask for a keyframe).
5. On `StartStream` with `media_over_session`: stream video as `TAG_VIDEO` RTP (section 7.1), **starting
   with a keyframe + parameter sets**; send audio as `TAG_AUDIO` RTP when asked (section 7.2). Refuse a
   request without `media_over_session`.
6. On `MediaNack([0])` produce a keyframe (with parameter sets).
7. On a re-request that only changes the bitrate keep the stream continuous; on any other change restart
   it far away in sequence space, with a keyframe.
8. Never stream a codec outside `decode_codecs` (when not empty).
9. Release all input when the session ends.

Should:

10. Keep a retransmit ring and answer `MediaNack` (advertise `nack`).
11. Send RS / XOR parity when asked, sized from `ClientStats` (advertise `fec`, `fec_rs`).
12. Stamp frames with their capture time; pace the video path.
13. Advertise `rfi` only if it really invalidates and tags; never answer `MediaRfi` with a keyframe.
14. Send audio parity when asked (`audio_fec`); let the core loop answer `ProbeReq` (`probe`).
15. Send `Stats(label)` after a stream starts and `Stats("!…")` on a failure; `Bye` when kicking.
16. Throttle wrong passwords; support the connect password, a one-time password and TOTP.
17. Forward rumble / DualSense output as `Rumble` / `Ds5Output`.

May ignore: every side channel of section 14, `loss_recovery`, `quality`, `game_mode`, `mute_host`,
`cursor_external`, `adapt`, `window_hwnd`, `display_idx`, HDR, 4:4:4, surround, raw audio, pen / touch /
gesture / pinch, `Ds5Input` (do not advertise the features).

## 17. Checklist — minimal client

Must:

1. Bind a `Node`, `register()` (needed for ID connects), `connect_pinned` / `connect_direct`.
2. `send_auth(password or "")`, loop on `recv_host_auth` (section 4.1).
3. `query_stream_caps`; refuse when there is no answer or no `mos`.
4. Send `StartStream` with `media_over_session: true`, a codec from the host's list, `decode_codecs`,
   `audio_port: 1` + `transmit_audio: true` for audio, a non-zero `bitrate_kbps`.
5. Send `Ping` about every 500 ms (the host drops a client that is silent for 6 s); end on `Bye` or when
   the host is silent for 5–8 s; send `Bye` when leaving.
6. Depacketize `TAG_VIDEO` (marker = end of access unit), wait for a keyframe **with its parameter
   sets** at start and after every unrepaired loss or sequence jump > 128, ask for one with
   `MediaNack([0])` (paced). Do not assume the first datagram to arrive is the stream's first.
7. Send input as `Input(...)`; repeat pad state about once a second.

Should:

8. Reorder, NACK and decode parity with `adapt::repair::RepairTracker`; set `fec`, `fec_rs`,
   `audio_fec`.
9. Run `adapt::Controller` and re-request on its decisions; send `ClientStats` every 2 s.
10. Use RFI when the host advertises it (`rfi: true`, `MediaRfi`, resume at the tag).
11. Reorder / conceal audio with `audio::AudioRepair`.
12. Push `PeerName` / `PeerId` after the stream request; pin the host key (TOFU).

May ignore: `Stats` labels, cursor messages (when `cursor_external` is false), every side channel,
`TAG_PROBE`, `TAG_DS5`, unknown `DataMsg` variants.

## 18. Ambiguities — could not be settled from code

1. **`audio_port` under media-over-session.** The desktop host starts audio iff `audio_port > 0` (and
   `transmit_audio`); the field is otherwise meaningless. Whether any released client sends
   `audio_port: 0` while wanting audio was not found; the engines follow the desktop host's rule.
2. **Sequence 0 in a NACK** is both "keyframe" and a real sequence number. Hosts treat any list
   containing 0 as a keyframe request; clients never list 0 for retransmission. A host cannot tell a
   third-party client that does.
3. **Second client while one is streaming.** Neither app refuses nor takes over: the desktop and the
   mobile host serve every session concurrently (no cap found; desk/host.rs:1219-1236,
   mob/host.rs:65-70). The PS5 has one encoder, so `pulsar-host-engine` deviates: a new session from the
   **same static key** takes the stream over (a reconnect); from another device it is accepted but its
   `StartStream` is refused with `Stats("!…busy…")` (`BusyPolicy::Refuse`, the default) or takes over
   (`BusyPolicy::Takeover`).
4. **Timestamp continuity across an encoder restart.** The desktop host restarts its timestamp epoch
   with each capture thread; the mobile depacketizer drops packets whose timestamp is 0–10 s behind the
   newest, so a host-initiated restart within the first 10 s of a stream could stall a mobile client
   until the timestamps catch up (client-initiated restarts rebuild the depacketizer). The engine avoids
   the question by never letting timestamps go backwards.
5. **Recovery frame position.** The desktop tags the frame it submits right after
   `nvEncInvalidateRefFrames`. On an encoder with frames in flight (the PS5: ~17.5 ms) the first frame
   read after `invalidate_from` may predate the invalidation; the tag would then sit one frame early.
   Unmeasured — `VideoStream::recovery_tag` (`RecoveryTag::Engine { after_frames }` or `Backend` + `FrameInfo::recovery`) lets the backend decide.
6. **Hardware decoders after RFI.** ProsperoSunshine notes the frame after an invalidation still lists
   the lost pictures in its reference set (FFmpeg needs `OUTPUT_CORRUPT`). How the desktop's and the
   phones' hardware decoders take such a PS5 recovery frame is unmeasured.
7. **`fps` on the wire is an integer.** The PS5 encodes 59.94; the engines call it 60. The capture-time
   timestamps carry the real cadence, so clients' estimators are not misled; `ClientStats::point` and
   the parity wait (`2000/fps + 8` ms) use the nominal value.
8. **`encoders` labels.** Free text; only `"software"` has a meaning to the desktop client (fps cap).
   The PS5 host reports the label the backend gives (suggested: `"ps5"`).
9. **Mobile host and passwords typed after `NeedPassword`.** The mobile host never reads them
   (section 4.2) — a behaviour difference between the apps, not a protocol rule; the engine follows the
   desktop.
10. **`Msg::Ok` after `StartStream` / `Launch`** is sent by `serve_with` and read by nobody; a client
    must tolerate it.
11. **Order of a stream's first datagrams through the relay.** In a relay-only run over
    relay.pulsardesk.com (2026-11-28, `testhost` → `testclient`) the stream's second packet (the PPS)
    arrived before its first (the SPS). A reorder buffer that takes the first arrival as the stream's
    first packet — the mobile client's, and this engine's before the fix — then drops the SPS as "already
    passed" and delivers a keyframe no decoder can start on, without ever asking for another. Whether the
    relay reorders back-to-back datagrams by design (several workers) was not looked into; the released
    clients' behaviour in that case was not tested.
12. **Clients that give up during authentication** just go away (no `Bye` exists before the serve
    loop); the host notices only through its 60 s idle / 120 s total limits. Harmless, but a host UI
    should not show such a session as "connecting" for that long.

## 19. Needed from core (not public at `11a886e`) and how the engines work around it

| Item | Why | Work-around |
| --- | --- | --- |
| A public way to recognise the host's `Ok` / `StreamCaps` outside `authenticate` / `query_stream_caps` | a client that owns its receive loop cannot re-query caps mid-session | the client engine queries caps once, before its loop starts (as both apps do) |
| `service::send_keepalive` takes `&mut Session`; there is no `send_keepalive_via(&SessionSender)` | pings from a task that does not own the session | the engine's receive loop owns the session and pings itself (as the apps do) |
| The desktop wire pacer (`pulsar-desktop/src-tauri/src/host/handlers/pacer.rs`) lives in the app | every host needs it | moved into pulsar-core (`adapt/pacer.rs`); the host engine uses it from there |
| The video / audio RTP packetizers and the client depacketizer, reorder buffer and RFI gate live in the apps (`pulsar-capture/src/rtp.rs`, `host/handlers/opus_rtp.rs`, `mobile/src/rtp.rs`, `pulsar-render/src/stream/rtp.rs`) | shared wire format with three copies | adapted into `crates/pulsar-rtp` (origin noted per file); constants pinned against core by tests |
| The host's auth gate (throttle, one-time password rotation, approval race, TOTP loop) lives in the desktop app (`src-tauri/src/auth.rs`, `pairing.rs`) | every host needs the same rules | re-implemented in `pulsar-host-engine/src/auth.rs` on core's public `service::*` auth helpers |
| `recovery_sei()` lives in `pulsar-capture/src/encode.rs`; core only has the UUID | hosts need the exact bytes | `pulsar_rtp::annexb::recovery_sei` |
| `adapt::memory`'s file is app-owned; `netpath::classify` may block (interface lookups) | per-peer start-rate memory | the client engine takes an optional start-rate hint from its caller instead |
