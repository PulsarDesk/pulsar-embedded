/* ui_fx.c - see ui_fx.h. The sounds and pulses are made here at start from a few numbers: short, quiet tones
 * of our own (not the console's sounds). GPL-3.0-or-later. */
#include "ui_fx.h"

#include <math.h>
#include <string.h>

#include "audio.h"
#include "haptics.h"

enum { RATE = 48000, MAX_FRAMES = RATE / 10 }; /* 100 ms at most */

struct clip {
	int16_t pcm[MAX_FRAMES * 2];
	size_t frames;
};

static struct clip sound[UI_FX_KINDS], pulse[UI_FX_KINDS];
static int ready;

/* A tone gliding from f0 to f1 Hz over `ms`, with a 1 ms attack and an exponential fall; `gain` 0..1. */
static void tone(struct clip *c, float f0, float f1, float ms, float gain, float decay)
{
	const size_t n = (size_t)(RATE * ms / 1000.0f);
	c->frames = n < MAX_FRAMES ? n : MAX_FRAMES;
	float phase = 0.0f;
	for (size_t i = 0; i < c->frames; i++) {
		const float t = (float)i / (float)c->frames;
		const float f = f0 + (f1 - f0) * t;
		phase += 2.0f * 3.14159265f * f / RATE;
		const float attack = i < RATE / 1000 ? (float)i / (RATE / 1000) : 1.0f;
		const float env = attack * expf(-decay * t);
		const int16_t v = (int16_t)(sinf(phase) * env * gain * 32767.0f);
		c->pcm[i * 2] = c->pcm[i * 2 + 1] = v;
	}
}

static void make(void)
{
	/* Moving the focus: a very short, soft tick. */
	tone(&sound[UI_FX_MOVE], 2600.0f, 2400.0f, 14.0f, 0.10f, 6.0f);
	/* Cross: a short rising blip. */
	tone(&sound[UI_FX_SELECT], 880.0f, 1320.0f, 45.0f, 0.16f, 4.0f);
	/* Circle: the same, falling. */
	tone(&sound[UI_FX_BACK], 1100.0f, 700.0f, 45.0f, 0.14f, 4.0f);
	/* Nothing there (a list's end, a disabled row): low and dull. */
	tone(&sound[UI_FX_EDGE], 300.0f, 260.0f, 30.0f, 0.10f, 5.0f);
	/* The actuators respond best around 100-250 Hz: a few cycles each. */
	tone(&pulse[UI_FX_MOVE], 190.0f, 190.0f, 10.0f, 0.55f, 3.0f);
	tone(&pulse[UI_FX_SELECT], 160.0f, 200.0f, 22.0f, 0.85f, 2.5f);
	tone(&pulse[UI_FX_BACK], 200.0f, 130.0f, 20.0f, 0.75f, 2.5f);
	tone(&pulse[UI_FX_EDGE], 110.0f, 110.0f, 18.0f, 0.6f, 2.0f);
	ready = 1;
}

void ui_fx_play(int kind, int pad, int with_sound, int with_pulse, int strength)
{
	if (kind < 0 || kind >= UI_FX_KINDS) return;
	if (!ready) make();
	if (with_sound) audio_push(sound[kind].pcm, sound[kind].frames);
	if (with_pulse && pad >= 0) {
		/* Light, medium, strong: the pulse scaled, clipped at full scale. */
		static const float gain[3] = {0.45f, 1.0f, 1.6f};
		const float g = gain[strength < 0 ? 0 : strength > 2 ? 2 : strength];
		static int16_t scaled[MAX_FRAMES * 2];
		const struct clip *c = &pulse[kind];
		for (size_t i = 0; i < c->frames * 2; i++) {
			const float v = c->pcm[i] * g;
			scaled[i] = (int16_t)(v > 32767.0f ? 32767.0f : v < -32767.0f ? -32767.0f : v);
		}
		haptics_pcm(pad, scaled, c->frames);
	}
}
