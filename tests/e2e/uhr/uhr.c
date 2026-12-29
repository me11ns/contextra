/* Gestellte Wanduhr der Abnahme (L-4): per LD_PRELOAD vor das unveraenderte Release-Binary
 * gesetzt. Verschoben wird nur CLOCK_REALTIME; die monotonen Uhren laufen echt. */
#define _GNU_SOURCE
#include <stdlib.h>
#include <sys/syscall.h>
#include <time.h>
#include <unistd.h>

int clock_gettime(clockid_t id, struct timespec *ts) {
    int result = (int)syscall(SYS_clock_gettime, id, ts);
    if (result == 0 && (id == CLOCK_REALTIME || id == CLOCK_REALTIME_COARSE)) {
        const char *offset = getenv("CONTEXTRA_E2E_CLOCK_OFFSET_S");
        if (offset != NULL) {
            ts->tv_sec += (time_t)atoll(offset);
        }
    }
    return result;
}
