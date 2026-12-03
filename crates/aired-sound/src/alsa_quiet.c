/*
 * Quiets alsa-lib's own error messages ("ALSA lib pcm.c:...: Unknown PCM ...") that it prints
 * to stderr while cpal and PortAudio probe ALSA configurations for hardware that is not there.
 * The errors still reach the callers as return codes; only the printing is dropped.
 *
 * alsa-lib calls the handler with printf-style variable arguments, so it must be a variadic C
 * function: a non-variadic function (from Rust or C) would be called with the wrong convention.
 * The prototypes are declared here rather than taken from <alsa/error.h> so that building does
 * not need the ALSA headers; they match alsa-lib's public API (stable since alsa-lib 1.0).
 */
#include <stdarg.h>

typedef void (*aired_snd_lib_error_handler_t)(const char *file, int line, const char *function,
                                              int err, const char *fmt, ...);

int snd_lib_error_set_handler(aired_snd_lib_error_handler_t handler);

static void aired_alsa_silent(const char *file, int line, const char *function, int err,
                              const char *fmt, ...)
{
    (void)file;
    (void)line;
    (void)function;
    (void)err;
    (void)fmt;
}

/* Installs the silent handler; returns alsa-lib's result (0 on success). */
int aired_alsa_quiet(void)
{
    return snd_lib_error_set_handler(aired_alsa_silent);
}
