#define _GNU_SOURCE
#include <limits.h>
#include <regex.h>
#include <stdlib.h>
#include <string.h>
#include <wchar.h>
#include <wctype.h>

/* GNU syntax flags and bitfields are defined by the target's regex.h. */
const char *sedx_compile(regex_t *regex, const char *pattern, size_t length,
                         int extended, int insensitive, int multiline, size_t *groups,
                         int *out_of_memory)
{
    reg_syntax_t syntax = extended ? RE_SYNTAX_POSIX_EXTENDED : RE_SYNTAX_POSIX_BASIC;
    syntax &= ~(RE_DOT_NOT_NULL | RE_UNMATCHED_RIGHT_PAREN_ORD);
    syntax |= RE_NO_POSIX_BACKTRACKING;
    if (!extended)
        syntax &= ~RE_CONTEXT_INVALID_DUP;
    if (insensitive)
        syntax |= RE_ICASE;
    if (multiline) {
        syntax &= ~RE_DOT_NEWLINE;
        syntax |= RE_HAT_LISTS_NOT_NEWLINE;
    }
    *regex = (regex_t){0};
    reg_syntax_t previous = re_set_syntax(syntax);
    const char *error = re_compile_pattern(pattern, length, regex);
    re_set_syntax(previous);
    *out_of_memory = 0;
    if (!error) {
        regex->newline_anchor = multiline;
        *groups = regex->re_nsub;
    } else {
        /* The GNU API returns only a string. Use the same locale and libc's
           REG_ESPACE message instead of relying on English text or errno. */
        char message[256];
        size_t needed = regerror(REG_ESPACE, NULL, message, sizeof message);
        *out_of_memory = needed <= sizeof message && strcmp(error, message) == 0;
    }
    return error;
}


/* Returns bytes consumed, or zero when sed copies the remaining bytes as-is.
   An invalid multibyte character is copied as one byte. */
size_t sedx_case_character(const char *input, size_t length, int upper,
                           char output[64], size_t *written)
{
    _Static_assert(MB_LEN_MAX <= 64, "case conversion buffer too small");
    if (MB_CUR_MAX == 1) {
        wint_t wc = btowc((unsigned char) *input);
        output[0] = wctob(upper ? towupper(wc) : towlower(wc));
        *written = 1;
        return 1;
    }

    wchar_t wc;
    mbstate_t state = {0};
    size_t read = mbrtowc(&wc, input, length, &state);
    if (read == 0 || read == (size_t) -2)
        return 0;
    if (read == (size_t) -1) {
        output[0] = *input;
        *written = 1;
        return 1;
    }
    state = (mbstate_t){0};
    *written = wcrtomb(output, upper ? towupper(wc) : towlower(wc), &state);
    return *written == (size_t) -1 ? 0 : read;
}

int sedx_multibyte_locale(void)
{
    return MB_CUR_MAX > 1;
}

size_t sedx_character_width(const char *input, size_t length, mbstate_t *state)
{
    size_t width = mbrtowc(NULL, input, length, state);
    /* GNU sed consumes one byte for NUL, invalid and incomplete sequences. */
    return width == 0 || width > length ? 1 : width;
}
