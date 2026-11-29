/* Menu sounds and controller pulses for moving, choosing and going back in the app's UI. GPL-3.0-or-later. */
#ifndef PULSAR_TERM_UI_FX_H
#define PULSAR_TERM_UI_FX_H

enum { UI_FX_MOVE, UI_FX_SELECT, UI_FX_BACK, UI_FX_EDGE, UI_FX_KINDS };

/* Plays one effect: the sound on the main port, the pulse on the pad's actuators (`pad` = its handle). */
void ui_fx_play(int kind, int pad, int with_sound, int with_pulse, int strength /* 0 light, 1 medium, 2 strong */);

#endif
