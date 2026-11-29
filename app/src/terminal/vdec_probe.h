/* A measurement for split screen: how many hardware decoders the title can hold at once, and how fast they decode
 * together. Runs once at start when /data/pulsar-ps5/vdecprobe exists (it is deleted), with the 1080p HEVC sample
 * /data/pulsar-ps5/captest-hevc-1080p.h265; the numbers go to the log. GPL-3.0-or-later. */
#ifndef PULSAR_TERM_VDEC_PROBE_H
#define PULSAR_TERM_VDEC_PROBE_H

void vdec_probe_run(void);

#endif
