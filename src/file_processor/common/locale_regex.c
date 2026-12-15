#define _GNU_SOURCE
#include <regex.h>

/* GNU syntax flags and bitfields are defined by the target's regex.h. */
const char *sedx_compile(regex_t *regex, const char *pattern, size_t length,
                         int extended, int insensitive, int multiline, size_t *groups)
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
    if (!error) {
        regex->newline_anchor = multiline;
        *groups = regex->re_nsub;
    }
    return error;
}
