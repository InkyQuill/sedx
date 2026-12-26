/* Linux/glibc allocation probe for bench-parallel-prepare.py. */
#include <errno.h>
#include <stdatomic.h>
#include <stdio.h>
#include <stdlib.h>

extern void *__libc_malloc(size_t);
extern void *__libc_calloc(size_t, size_t);
extern void *__libc_realloc(void *, size_t);
extern void *__libc_memalign(size_t, size_t);

static _Atomic size_t calls;
static _Atomic size_t bytes;

static void *record(void *pointer, size_t size)
{
    if (pointer != NULL) {
        atomic_fetch_add_explicit(&calls, 1, memory_order_relaxed);
        atomic_fetch_add_explicit(&bytes, size, memory_order_relaxed);
    }
    return pointer;
}

void *malloc(size_t size)
{
    return record(__libc_malloc(size), size);
}

void *calloc(size_t count, size_t size)
{
    return record(__libc_calloc(count, size), count * size);
}

void *realloc(void *pointer, size_t size)
{
    return record(__libc_realloc(pointer, size), size);
}

void *aligned_alloc(size_t alignment, size_t size)
{
    return record(__libc_memalign(alignment, size), size);
}

int posix_memalign(void **pointer, size_t alignment, size_t size)
{
    if (alignment < sizeof(void *) || (alignment & (alignment - 1)) != 0)
        return EINVAL;
    int saved_errno = errno;
    void *result = record(__libc_memalign(alignment, size), size);
    errno = saved_errno;
    if (result == NULL)
        return ENOMEM;
    *pointer = result;
    return 0;
}

__attribute__((destructor))
static void report(void)
{
    const char *path = getenv("SEDX_BENCH_ALLOCATIONS");
    if (path == NULL)
        return;
    size_t count = atomic_load_explicit(&calls, memory_order_relaxed);
    size_t requested = atomic_load_explicit(&bytes, memory_order_relaxed);
    FILE *output = fopen(path, "w");
    if (output != NULL) {
        fprintf(output, "%zu %zu\n", count, requested);
        fclose(output);
    }
}
