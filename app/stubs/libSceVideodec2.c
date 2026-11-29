/* libSceVideodec2.c - link-time import stub for the system video decoder (spec 1.5, 4.1, 4.2).
 *
 * The payload SDK has no stub for libSceVideodec2. build.sh compiles this file into
 * build/stubs/libSceVideodec2.so with the soname "libSceVideodec2.prx"; the linker resolves
 * calls against it and the converter turns them into imports from that system module. The
 * bodies below are never packaged and never run.
 *
 * Signatures as in spec 4.2: every call returns int32_t, 0 on success, 0x811dxxxx on failure;
 * `queue` and `decoder` are opaque handles; the structures are described in spec 4.3.
 */
#include <stdint.h>

int32_t sceVideodec2QueryComputeMemoryInfo(void *compute_memory_out)
{
    (void)compute_memory_out;
    return 0;
}

int32_t sceVideodec2AllocateComputeQueue(const void *compute_config, const void *compute_memory, void **queue)
{
    (void)compute_config;
    (void)compute_memory;
    (void)queue;
    return 0;
}

int32_t sceVideodec2ReleaseComputeQueue(void *queue)
{
    (void)queue;
    return 0;
}

int32_t sceVideodec2QueryDecoderMemoryInfo(const void *decoder_config, void *decoder_memory_out)
{
    (void)decoder_config;
    (void)decoder_memory_out;
    return 0;
}

int32_t sceVideodec2CreateDecoder(const void *decoder_config, const void *decoder_memory, void **decoder)
{
    (void)decoder_config;
    (void)decoder_memory;
    (void)decoder;
    return 0;
}

int32_t sceVideodec2Reset(void *decoder)
{
    (void)decoder;
    return 0;
}

int32_t sceVideodec2Decode(void *decoder, void *input, void *frame, void *output)
{
    (void)decoder;
    (void)input;
    (void)frame;
    (void)output;
    return 0;
}

int32_t sceVideodec2Flush(void *decoder, void *frame, void *output)
{
    (void)decoder;
    (void)frame;
    (void)output;
    return 0;
}

int32_t sceVideodec2DeleteDecoder(void *decoder)
{
    (void)decoder;
    return 0;
}

/* Named in spec 4.1 only (declared by ProsperoLight, never called); exported for completeness. */
int32_t sceVideodec2MapDirectMemory(void *map_request)
{
    (void)map_request;
    return 0;
}
