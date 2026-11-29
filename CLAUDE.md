# pulsar-embedded — Pulsar on a jailbroken PS5 (TVs later)

`host.elf` (ELF payload: this console as a Pulsar host) and the Pulsar app (title `PPSA78572`: client + host
control). What it is, layout, build, install and test tools: [README.md](README.md).

## Read first

| Topic | File |
| --- | --- |
| State and what is open (public summary; the detailed work log is private, `../pulsar-ps5-private/status.md`) | [docs/agents/status.md](docs/agents/status.md) |
| Rust on the PS5 (target, libc ABI fixes, shims, build recipe) | [docs/agents/rust-on-ps5.md](docs/agents/rust-on-ps5.md) |
| Latency and frame-rate findings of the console's encoder | [docs/agents/latency-fps.md](docs/agents/latency-fps.md) |
| Title <-> payload messages | [docs/spec/terminal-protocol.md](docs/spec/terminal-protocol.md) |
| Capture / session protocol / virtual input / native app facts | [docs/spec/](docs/spec/) |
| The title's build pipeline | [app/README.md](app/README.md) |
| GPU compute (AGC, our shaders, toolchain) | [docs/agents/gpu.md](docs/agents/gpu.md) |

## Rules

- Own code written from the specs in `docs/spec/`; the reference clones (`../../ps5upload`, `../../ProsperoLight`,
  `../../ProsperoSunshine`) are for facts when stuck, not for code.
- Not in scope, ever: changing the console's system software (for example to lift the encoder's 60 fps limit).
- Access settings (unattended access, fixed passwords) are the user's to change, on any machine.
- The title's heap gives small blocks only: megabyte buffers are mapped once (`link_init`, `vdec.c`), never `malloc`ed.
- Title threads are never named (naming hangs); the title never returns from `main` (exit = `sceSystemServiceLoadExec("exit")`).
- Console tools: ps5upload MCP with `console:` set to the console's address (kept in the private notes, outside
  this repository); its delete / kill / power tools need the user's
  confirmation. Close the app or stop the payload through `/data/pulsar-ps5/demo` (`exit` / `quit`) instead.
- Read console logs by offset (`files_stat`, then `files_read` with `offset`): `host.log` grows large.
- After a change: `cargo test -p pulsar-ps5-host` (in `ps5/`), `cargo test --workspace` (here), the simulator
  (`ps5/sim`) for UI flows, then the console.
