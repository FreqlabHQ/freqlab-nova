/*
 * The LV2 log feature's printf and vprintf, which take C variable arguments: each formats
 * its message into a line and hands the line to the host's sink, with the message's type.
 * The sink neither blocks nor allocates, so a plugin may log from its audio thread.
 */

#include <stdarg.h>
#include <stdint.h>
#include <stdio.h>

/* What the host is handed a line with: its own handle, the type's URID, the text. */
typedef void (*nova_lv2_log_sink)(void *handle, uint32_t type, const char *text);

/* LV2_Log_Log, then the host's sink. */
typedef struct {
    void *handle;
    int (*printf)(void *handle, uint32_t type, const char *format, ...);
    int (*vprintf)(void *handle, uint32_t type, const char *format, va_list args);
    nova_lv2_log_sink sink;
    void *sink_handle;
} nova_lv2_log;

/* A line's longest text, past which it is cut. */
#define NOVA_LV2_LOG_LINE 512

static int nova_lv2_log_vprintf(void *handle, uint32_t type, const char *format, va_list args)
{
    nova_lv2_log *log = (nova_lv2_log *)handle;
    char line[NOVA_LV2_LOG_LINE];
    int written;
    if (!log || !format) {
        return 0;
    }
    written = vsnprintf(line, sizeof line, format, args);
    if (written < 0) {
        return written;
    }
    log->sink(log->sink_handle, type, line);
    return written;
}

static int nova_lv2_log_printf(void *handle, uint32_t type, const char *format, ...)
{
    va_list args;
    int written;
    va_start(args, format);
    written = nova_lv2_log_vprintf(handle, type, format, args);
    va_end(args);
    return written;
}

void nova_lv2_log_init(nova_lv2_log *log, nova_lv2_log_sink sink, void *sink_handle)
{
    log->handle = log;
    log->printf = nova_lv2_log_printf;
    log->vprintf = nova_lv2_log_vprintf;
    log->sink = sink;
    log->sink_handle = sink_handle;
}
