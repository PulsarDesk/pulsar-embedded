/* check.h - the whole test framework: CHECK counts and reports, test_result ends the program. */
#ifndef PULSAR_TEST_CHECK_H
#define PULSAR_TEST_CHECK_H

#include <stdio.h>

static int checks_run;
static int checks_failed;

#define CHECK(condition)                                                              \
    do {                                                                              \
        ++checks_run;                                                                 \
        if (!(condition)) {                                                           \
            if (++checks_failed <= 20)                                                \
                printf("  FAILED %s:%d: %s\n", __FILE__, __LINE__, #condition);       \
        }                                                                             \
    } while (0)

static inline int test_result(const char *name)
{
    printf("%s: %d checks, %d failed\n", name, checks_run, checks_failed);
    return checks_failed ? 1 : 0;
}

#endif
