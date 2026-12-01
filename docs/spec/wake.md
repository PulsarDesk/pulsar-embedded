# Waking the console from rest mode

A PS5 in rest mode powers up when a device on its network sends a DDP `WAKEUP` (UDP 9302) carrying the
`user-credential` of a Remote Play registration, provided **Settings › System › Power Saving › Features Available in
Rest Mode › Enable Turning On PS5 from Network** is on. The payload makes that registration itself
(`ps5/host/src/wake.rs`); the message is `pulsar_core::wake`.

## Registration (payload, once)

At payload start, `/data/pulsar-ps5/wake.json` is read. Valid = `regist_key` whose credential equals the stored
`credential`, and a MAC address. Without one, a thread named `wake` tries up to four times (after 10 s, 60 s, 5 min,
15 min), then gives up until the next start. One attempt, each step in `host.log` as `wake: …`:

1. The interfaces' MAC addresses (`getifaddrs`, `AF_LINK`).
2. Remote Play on: registry int `1098973184` (`rp_enable`) set to 1 when it is not (a PIN is unusable while it is 0).
3. The account: the user in front, else each signed-in user; its registry slot is the one whose user id key
   `125829376 + (slot-1)*65536` holds the user id; the PSN account id is the 8-byte binary key
   `125830400 + (slot-1)*65536`, sent as base64. All zero = a local account: refused (sign in to PSN, or np-fake-signin).
4. `libSceRemoteplay.sprx`: `sceRemoteplayInitialize(NULL, 0)` (`0x80FC0003` = already up = fine),
   `sceRemoteplayGeneratePinCode(&pin)` (the PIN is never logged).
5. `SRC3` to UDP 9295, answer `RES3` (logged, not fatal), then one HTTP POST to TCP 9295 on `127.0.0.1` (then the LAN
   address): `POST /sie/ps5/rp/sess/rgst`, `RP-Version: 1.0`, body = 480 bytes of padding + an AES-128-CFB128 record
   `Client-Type: <windows client type>\r\nNp-AccountId: <base64>\r\n`.
   - padding: all `'A'`; key offset = `padding[0x18d] & 0x1f`; table offset = `padding[0] >> 3`;
   - nonce: 16 random bytes, hidden as `(nonce[i] ^ AERO[i*32 + table offset]) + 0xd3 + i`, bytes 8..16 at 0xc7,
     bytes 0..8 at 0x191;
   - key: `INIT[(i*32 + key offset) % 512]`, last four bytes XOR the PIN (big endian);
   - IV: HMAC-SHA256(fixed 16-byte key, nonce ‖ counter 0 as u64 BE), first 16 bytes.
   A refusal is HTTP ≥ 300 with `RP-Application-Reason` (`80108b09` wrong PIN, `80108b03` not ready, `80108b02`
   account refused). The reply body decrypts with the same key and IV to `PS5-RegistKey`, `PS5-Mac`, `PS5-Nickname`, `RP-Key`.
6. `sceRemoteplayConfirmDeviceRegist(&status, &err)` after the exchange (never before: it settles the pending
   registration and the request is then refused 80108b03). On failure `sceRemoteplayNotifyPinCodeError(1)`.
7. credential = the regist key hex-decoded, cut at the first NUL, that text read as hex. `wake.json` =
   `{regist_key, credential, mac, registered_at}`. Delete it to register again.

The registration adds one entry to the console's Remote Play device list.

## To clients

`HostExtras::wake_info` (pulsar-host-engine) is asked at the start of each session let in as paired, with the
password or with the one-time password, never a view-only one (not unattended, operator approval or reconnect
grace). When it answers, the session's first data messages include `DataMsg::WakeInfo { mac, credential, port: 9302 }`.

## Not done / to verify on the console

- The rest-mode setting "turn on from network" is not set: its registry key is unknown here. The user turns it on.
- Symbol names, call shapes and registry keys come from ps5upload's payload (measured there on 9.60–13.60); whether
  the payload needs the debugger credentials for the registry or Remote Play (`with_rights` retries with them), whether
  the console's Remote Play service answers on loopback, and the MAC from `getifaddrs` are unverified here.
