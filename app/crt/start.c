/* start.c - process entry of the title (spec 2.1). Linked instead of the payload SDK's crt1.o.
 *
 * Own code, written from the start-up sequence the spec records: the system loader enters
 * `_start` with a pointer to the process parameters and a loader teardown function; argc is the
 * 32-bit integer at offset 0 of the parameter block and argv starts at offset 8.
 *
 *   1. _init_env(parameters)            runtime initialisation, imported from libSceLibcInternal
 *   2. atexit(teardown), atexit(_fini)  registered for completeness; this title never exits
 *   3. .preinit_array, .init_array      constructors (none in plain C, kept for C++/Rust objects)
 *   4. main(argc, argv, NULL)
 *
 * A title must never return from main and never call exit(): both crash it. If main does
 * return, this code sleeps until the system removes the process.
 *
 * `_init` and `_fini` are defined on purpose: the linker then writes DT_INIT / DT_FINI, as in
 * the executables this layout was measured with.
 */
#include <stddef.h>
#include <stdint.h>

typedef void (*function_t)(void);

void _init_env(void *process_parameters);
int atexit(function_t callback);
int sceKernelUsleep(uint32_t microseconds);
int main(int argc, char **argv, char **envp);

/* Bounds provided by the linker script. */
extern function_t __preinit_array_start[] __attribute__((weak));
extern function_t __preinit_array_end[] __attribute__((weak));
extern function_t __init_array_start[] __attribute__((weak));
extern function_t __init_array_end[] __attribute__((weak));
extern function_t __fini_array_start[] __attribute__((weak));
extern function_t __fini_array_end[] __attribute__((weak));

void _init(void)
{
    for (function_t *entry = __preinit_array_start; entry != __preinit_array_end; ++entry)
        (*entry)();
    for (function_t *entry = __init_array_start; entry != __init_array_end; ++entry)
        (*entry)();
}

void _fini(void)
{
    for (function_t *entry = __fini_array_end; entry != __fini_array_start;)
        (*--entry)();
}

/* force_align_arg_pointer: do not depend on how the loader aligned the stack at entry. */
__attribute__((noreturn, force_align_arg_pointer, visibility("default"))) void
_start(void *process_parameters, function_t loader_teardown)
{
    const int argc = *(const int *)process_parameters;
    char **argv = (char **)((uint8_t *)process_parameters + sizeof(uint64_t));

    _init_env(process_parameters);
    if (loader_teardown != NULL)
        (void)atexit(loader_teardown);
    (void)atexit(_fini);
    _init();
    (void)main(argc, argv, NULL);
    for (;;)
        (void)sceKernelUsleep(1000000);
}
