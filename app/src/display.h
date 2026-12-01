/* display.h - software framebuffer on VideoOut (spec 3a): two tiled RGBA8 buffers in direct
 * memory, CPU blit of the damaged parts of a row-linear back buffer, vsynced flips.
 */
#ifndef PULSAR_DISPLAY_H
#define PULSAR_DISPLAY_H

#include <stdint.h>

#include "gfx.h"

/* The canvas (the UI layer) is always this size. The scan-out buffers are this size too, or 3840x2160
 * (display_set_size); a larger screen gets the canvas scaled up through display_gpu_blit. VideoOut registers
 * 1920x1080 and 3840x2160 buffers; 2560x1440 is refused (0x80290005, fw 13.60). */
#define FB_WIDTH 1920
#define FB_HEIGHT 1080

typedef struct {
    int ready;              /* buffers registered: frames can be presented */
    int handle;             /* sceVideoOutOpen result */
    int request;            /* output request in force: 1 = default, 15 = 120 Hz */
    int tries_120;          /* how often 120 Hz was asked for */
    int support_rc;         /* last sceVideoOutIsOutputSupported(15) result (> 0 = supported) */
    int configure_rc;       /* last sceVideoOutConfigureOutput result */
    int register_rc;        /* last sceVideoOutRegisterBuffers2 result */
    int flip_events;        /* 1: flip event queue wakes the waiter, 0: 500 us polling */
    int memory_type;        /* direct memory type the buffers got (3 or 12) */
    int hdr;                /* 1: the buffers are registered as HDR10 (R10G10B10A2, BT.2020/PQ) */
    uint32_t width, height; /* the scan-out buffers (FB_WIDTH x FB_HEIGHT or 3840x2160) */
    uint32_t max_height;    /* the largest buffer the memory holds */

    int resolution_rc;      /* sceVideoOutGetResolutionStatus */
    uint32_t full_width, full_height, pane_width, pane_height;
    uint64_t refresh_id;    /* 3 = 59.94 Hz, 13 = 119.88 Hz, 35 = 89.91 Hz */
    int vrr;                /* 1: the output was released from its fixed rate (variable refresh asked for and the
                             * call took it; the TV may still run fixed: the call does not prove it) */
    int vrr_rc;             /* last unpeg (or peg) result; 0 before any */

    uint32_t frames;        /* flips submitted and waited for */
    uint64_t flips_completed; /* flip status word 0: flips the system completed */
    uint32_t submit_errors; /* sceVideoOutSubmitFlip failures */
    int last_submit_rc;
    uint32_t flip_timeouts; /* flips not seen complete within the budget */
    uint32_t blit_us;       /* last frame: copy + cache flush into the tiled buffer */
    uint32_t wait_us;       /* last frame: submit until a buffer was free for the next one */
    uint32_t buffers;       /* scan-out buffers allocated (2-4) */
    uint32_t in_flight;     /* last frame: flips still queued after the submit returned */
    uint32_t blit_lines;    /* last frame: 64-byte lines written */
} display_info_t;

/* Allocate the buffers and open VideoOut at the default refresh. 0 or a negative error. */
int display_open(void);

/* Show the canvas: copy what changed (canvas->damage, or everything if `full`) into the
 * buffer that is not on screen, flip to it at the next vblank and wait until the flip is
 * complete. Clears canvas->damage. Without a display it sleeps one 60 Hz frame. */
int display_present(canvas_t *canvas, int full);

/* The two halves of display_present, for a caller that shares the canvas with another thread:
 * display_blit copies (hold the canvas's lock around it), display_flip shows what was copied
 * and waits for the flip (no lock needed). */
void display_blit(canvas_t *canvas, int full);
/* Optional: copies a rectangle of the UI layer into the back buffer (width x height) on the GPU, the rectangle in
 * the buffer's pixels (the layer scaled when the buffer is larger); 0 when it did (else the CPU copies, same size
 * only). */
extern int (*display_gpu_blit)(uint8_t *tiled, uint32_t width, uint32_t height, const uint32_t *layer, int x0, int y0, int x1,
                               int y1);
int display_flip(void);

/* Flips that may stay queued after display_flip returns (bounded by the buffers - 2): 0 waits for every flip, 1
 * draws the next picture while one waits for its refresh, 2 lets a burst of pictures queue up (frame pacing). */
void display_set_max_pending(int n);

/* The tiled buffer that is not on screen, for a caller that writes whole frames itself (video),
 * or NULL without a display. Follow with display_flip. Both buffers then hold something the
 * canvas does not know: call display_invalidate before the canvas is presented again. */
uint8_t *display_back(void);
void display_invalidate(void);

/* Switch the output request (1 = default, 15 = 120 Hz) by closing and reopening VideoOut,
 * the only order measured on a console. Falls back to request 1 if 15 is refused.
 * Returns the request now in force, or a negative error if no display is left. */
int display_set_request(int request);

/* Register the buffers as HDR10 (1) or RGBA8 sRGB (0): close and reopen VideoOut as for the output request (the
 * television may stay dark for a few seconds). Returns the state now in force, or a negative error. */
int display_set_hdr(int on);

/* Register buffers of another size (FB_WIDTH x FB_HEIGHT or 3840x2160): close and reopen VideoOut as above. A size
 * that does not fit or is refused falls back to FB_WIDTH x FB_HEIGHT. Returns the height now in force, or a negative
 * error. Larger than the canvas needs display_gpu_blit. */
int display_set_size(uint32_t width, uint32_t height);

/* Variable refresh rate (VRR) on (1) or off (0), for this and every later open: on releases the output from its
 * fixed rate (sceVideoOutVrrUnpegFromFixedRate) when the 120 Hz output is in force, off pegs it again
 * (sceVideoOutVrrPegToFixedRate) if it was released. A refused release leaves the output fixed. Returns
 * display_info()->vrr. The title declares VRR in param.json (attribute3 0x40000). */
int display_set_vrr(int on);

/* Re-read the output resolution and refresh id into display_info(). */
void display_update_status(void);

/* Drain flips, restore the default output, close VideoOut, release the buffers. */
void display_close(void);

const display_info_t *display_info(void);
const char *display_refresh_name(uint64_t refresh_id);

#endif
