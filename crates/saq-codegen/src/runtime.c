// Saq runtime. This file is compiled with the host C compiler and linked into
// every native Saq program. Rc<T> uses reference counting; Gc<T> uses a small
// conservative mark-sweep collector with compiler-registered root slots. Async
// task handles remain opaque to the ABI.

#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>
#include <pthread.h>

void saq_gc_register_frame(void *frame, const unsigned long long *offsets, unsigned long long count);
void saq_gc_unregister_frame(void *frame);

void saq_print_i64(long long value) { printf("%lld", value); }
void saq_print_u64(unsigned long long value) { printf("%llu", value); }
void saq_print_f64(double value) { printf("%.17g", value); }
void saq_print_bool(int value) { fputs(value ? "true" : "false", stdout); }
void saq_print_newline(void) { fputc('\n', stdout); }

static void saq_write_utf8(unsigned int cp) {
    if (cp <= 0x7f) {
        fputc((int)cp, stdout);
    } else if (cp <= 0x7ff) {
        fputc((int)(0xc0 | (cp >> 6)), stdout);
        fputc((int)(0x80 | (cp & 0x3f)), stdout);
    } else if (cp <= 0xffff) {
        fputc((int)(0xe0 | (cp >> 12)), stdout);
        fputc((int)(0x80 | ((cp >> 6) & 0x3f)), stdout);
        fputc((int)(0x80 | (cp & 0x3f)), stdout);
    } else {
        fputc((int)(0xf0 | (cp >> 18)), stdout);
        fputc((int)(0x80 | ((cp >> 12) & 0x3f)), stdout);
        fputc((int)(0x80 | ((cp >> 6) & 0x3f)), stdout);
        fputc((int)(0x80 | (cp & 0x3f)), stdout);
    }
}

void saq_print_char(int code_point) { saq_write_utf8((unsigned int)code_point); }

void saq_print_str(const char *data, unsigned long long length) {
    if (length > 0 && data != NULL) {
        fwrite(data, 1, (size_t)length, stdout);
    }
}

void saq_panic(const char *message, unsigned long long length) {
    fflush(stdout);
    fputs("saq panic: ", stderr);
    if (message != NULL && length > 0) {
        fwrite(message, 1, (size_t)length, stderr);
    }
    fputc('\n', stderr);
    abort();
}

void saq_contract_fail(const char *message, unsigned long long length) {
    fflush(stdout);
    fputs("saq contract violation: ", stderr);
    if (message != NULL && length > 0) {
        fwrite(message, 1, (size_t)length, stderr);
    }
    fputc('\n', stderr);
    abort();
}

void saq_bounds_fail(const char *message, unsigned long long length) {
    fflush(stdout);
    fputs("saq index out of bounds: ", stderr);
    if (message != NULL && length > 0) {
        fwrite(message, 1, (size_t)length, stderr);
    }
    fputc('\n', stderr);
    abort();
}

void saq_div_zero(void) {
    fflush(stdout);
    fputs("saq division by zero\n", stderr);
    abort();
}

void saq_assert_fail(const char *message, unsigned long long length) {
    fflush(stdout);
    fputs("saq assertion failed: ", stderr);
    if (message != NULL && length > 0) {
        fwrite(message, 1, (size_t)length, stderr);
    }
    fputc('\n', stderr);
    abort();
}

static long long saq_live_alloc_count = 0;

void *saq_alloc(unsigned long long size) {
    if (size == 0) {
        size = 1;
    }
    void *pointer = malloc((size_t)size);
    if (pointer == NULL) {
        fputs("saq allocation failed\n", stderr);
        abort();
    }
    saq_live_alloc_count += 1;
    return pointer;
}

void *saq_alloc_zeroed(unsigned long long size) {
    if (size == 0) {
        size = 1;
    }
    void *pointer = calloc(1, (size_t)size);
    if (pointer == NULL) {
        fputs("saq allocation failed\n", stderr);
        abort();
    }
    saq_live_alloc_count += 1;
    return pointer;
}

void saq_free(void *pointer) {
    if (pointer == NULL) {
        return;
    }
    saq_live_alloc_count -= 1;
    free(pointer);
}

long long saq_live_allocations(void) { return saq_live_alloc_count; }

/* ---------------------------------------------------------------- Rc<T> */

typedef void (*SaqDropFn)(void *);

typedef struct {
    unsigned long long strong;
    SaqDropFn drop;
} SaqRcHeader;

void *saq_rc_new(unsigned long long size, void *drop, const void *value) {
    if (size == 0) {
        size = 1;
    }
    unsigned long long total = sizeof(SaqRcHeader) + size;
    SaqRcHeader *header = (SaqRcHeader *)saq_alloc(total);
    header->strong = 1;
    header->drop = (SaqDropFn)drop;
    void *payload = (char *)header + sizeof(SaqRcHeader);
    if (value != NULL) {
        memcpy(payload, value, (size_t)size);
    }
    return payload;
}

void *saq_rc_retain(void *payload) {
    if (payload == NULL) {
        return NULL;
    }
    SaqRcHeader *header = (SaqRcHeader *)((char *)payload - sizeof(SaqRcHeader));
    header->strong += 1;
    return payload;
}

unsigned long long saq_rc_count(void *payload) {
    if (payload == NULL) {
        return 0;
    }
    SaqRcHeader *header = (SaqRcHeader *)((char *)payload - sizeof(SaqRcHeader));
    return header->strong;
}

void saq_rc_release(void *payload) {
    if (payload == NULL) {
        return;
    }
    SaqRcHeader *header = (SaqRcHeader *)((char *)payload - sizeof(SaqRcHeader));
    if (header->strong > 1) {
        header->strong -= 1;
        return;
    }
    if (header->drop != NULL) {
        header->drop(payload);
    }
    saq_free(header);
}

/* ---------------------------------------------------------------- Gc<T> */

typedef struct SaqGcHandle {
    void *object;
    unsigned long long size;
    SaqDropFn drop;
    int marked;
    struct SaqGcHandle *next;
} SaqGcHandle;

static SaqGcHandle *saq_gc_handles = NULL;
static unsigned long long saq_gc_object_count = 0;
static unsigned long long saq_gc_move_count = 0;
static unsigned char *saq_gc_from = NULL;
static unsigned char *saq_gc_to = NULL;
static unsigned long long saq_gc_from_used = 0;
static unsigned long long saq_gc_to_used = 0;
#define SAQ_GC_ARENA_CAPACITY (4ULL * 1024ULL * 1024ULL)
#define SAQ_GC_MAX_ROOTS 4096

static void **saq_gc_roots[SAQ_GC_MAX_ROOTS];
static unsigned long long saq_gc_root_count = 0;

typedef struct SaqGcFrameRoots {
    void *frame;
    unsigned long long count;
    unsigned long long *offsets;
    struct SaqGcFrameRoots *next;
} SaqGcFrameRoots;

static SaqGcFrameRoots *saq_gc_frames = NULL;
static pthread_mutex_t saq_gc_lock = PTHREAD_MUTEX_INITIALIZER;

static void saq_gc_ensure_arenas(void) {
    if (saq_gc_from == NULL) {
        saq_gc_from = (unsigned char *)malloc(SAQ_GC_ARENA_CAPACITY);
        saq_gc_to = (unsigned char *)malloc(SAQ_GC_ARENA_CAPACITY);
        if (saq_gc_from == NULL || saq_gc_to == NULL) {
            fputs("saq GC arena allocation failed\n", stderr);
            abort();
        }
    }
}

static void *saq_gc_arena_alloc(unsigned char *arena, unsigned long long *used, unsigned long long size) {
    unsigned long long aligned = (size + 15ULL) & ~15ULL;
    if (*used + aligned > SAQ_GC_ARENA_CAPACITY) {
        fputs("saq GC arena exhausted\n", stderr);
        abort();
    }
    void *pointer = arena + *used;
    *used += aligned;
    return pointer;
}

void saq_gc_register_frame(void *frame, const unsigned long long *offsets, unsigned long long count) {
    if (frame == NULL || count == 0) {
        return;
    }
    pthread_mutex_lock(&saq_gc_lock);
    SaqGcFrameRoots *entry = (SaqGcFrameRoots *)malloc(sizeof(SaqGcFrameRoots));
    if (entry == NULL) {
        abort();
    }
    entry->frame = frame;
    entry->count = count;
    entry->offsets = (unsigned long long *)malloc(sizeof(unsigned long long) * count);
    if (entry->offsets == NULL) {
        abort();
    }
    memcpy(entry->offsets, offsets, sizeof(unsigned long long) * count);
    entry->next = saq_gc_frames;
    saq_gc_frames = entry;
    pthread_mutex_unlock(&saq_gc_lock);
}

void saq_gc_unregister_frame(void *frame) {
    pthread_mutex_lock(&saq_gc_lock);
    SaqGcFrameRoots **cursor = &saq_gc_frames;
    while (*cursor != NULL) {
        SaqGcFrameRoots *entry = *cursor;
        if (entry->frame == frame) {
            *cursor = entry->next;
            free(entry->offsets);
            free(entry);
            pthread_mutex_unlock(&saq_gc_lock);
            return;
        }
        cursor = &entry->next;
    }
    pthread_mutex_unlock(&saq_gc_lock);
}

void *saq_gc_new(unsigned long long size, void *drop, const void *value) {
    if (size == 0) {
        size = 1;
    }
    pthread_mutex_lock(&saq_gc_lock);
    saq_gc_ensure_arenas();
    void *payload = saq_gc_arena_alloc(saq_gc_from, &saq_gc_from_used, size);
    if (value != NULL) {
        memcpy(payload, value, (size_t)size);
    }
    SaqGcHandle *handle = (SaqGcHandle *)malloc(sizeof(SaqGcHandle));
    if (handle == NULL) {
        abort();
    }
    handle->object = payload;
    handle->size = size;
    handle->drop = (SaqDropFn)drop;
    handle->marked = 0;
    handle->next = saq_gc_handles;
    saq_gc_handles = handle;
    saq_gc_object_count += 1;
    pthread_mutex_unlock(&saq_gc_lock);
    return handle;
}

void *saq_gc_get(void *handle) {
    if (handle == NULL) {
        return NULL;
    }
    pthread_mutex_lock(&saq_gc_lock);
    void *object = ((SaqGcHandle *)handle)->object;
    pthread_mutex_unlock(&saq_gc_lock);
    return object;
}

unsigned long long saq_gc_mark(void) {
    pthread_mutex_lock(&saq_gc_lock);
    unsigned long long mark = saq_gc_root_count;
    pthread_mutex_unlock(&saq_gc_lock);
    return mark;
}

void saq_gc_root(void **slot) {
    pthread_mutex_lock(&saq_gc_lock);
    if (saq_gc_root_count >= SAQ_GC_MAX_ROOTS) {
        fputs("saq GC root overflow\n", stderr);
        abort();
    }
    saq_gc_roots[saq_gc_root_count++] = slot;
    pthread_mutex_unlock(&saq_gc_lock);
}

void saq_gc_unroot_to(unsigned long long mark) {
    pthread_mutex_lock(&saq_gc_lock);
    if (mark < saq_gc_root_count) {
        saq_gc_root_count = mark;
    }
    pthread_mutex_unlock(&saq_gc_lock);
}

static SaqGcHandle *saq_gc_find_handle(void *candidate) {
    for (SaqGcHandle *handle = saq_gc_handles; handle != NULL; handle = handle->next) {
        if ((void *)handle == candidate) {
            return handle;
        }
    }
    return NULL;
}

static void saq_gc_mark_handle(SaqGcHandle *handle) {
    if (handle == NULL || handle->marked) {
        return;
    }
    handle->marked = 1;
    unsigned char *start = (unsigned char *)handle->object;
    for (unsigned long long offset = 0; offset + sizeof(uintptr_t) <= handle->size;
         offset += sizeof(uintptr_t)) {
        uintptr_t word = 0;
        memcpy(&word, start + offset, sizeof(word));
        if (word != 0) {
            SaqGcHandle *nested = saq_gc_find_handle((void *)word);
            if (nested != NULL) {
                saq_gc_mark_handle(nested);
            }
        }
    }
}

static unsigned long long saq_gc_collect_locked(void) {
    for (SaqGcHandle *handle = saq_gc_handles; handle != NULL; handle = handle->next) {
        handle->marked = 0;
    }
    for (unsigned long long index = 0; index < saq_gc_root_count; index++) {
        void **slot = saq_gc_roots[index];
        if (slot != NULL && *slot != NULL) {
            saq_gc_mark_handle(saq_gc_find_handle(*slot));
        }
    }
    for (SaqGcFrameRoots *entry = saq_gc_frames; entry != NULL; entry = entry->next) {
        for (unsigned long long index = 0; index < entry->count; index++) {
            void *slot = (char *)entry->frame + entry->offsets[index];
            void *handle_pointer = NULL;
            memcpy(&handle_pointer, slot, sizeof(handle_pointer));
            if (handle_pointer != NULL) {
                saq_gc_mark_handle(saq_gc_find_handle(handle_pointer));
            }
        }
    }
    saq_gc_to_used = 0;
    unsigned long long collected = 0;
    SaqGcHandle **cursor = &saq_gc_handles;
    while (*cursor != NULL) {
        SaqGcHandle *handle = *cursor;
        if (!handle->marked) {
            *cursor = handle->next;
            if (handle->drop != NULL) {
                handle->drop(handle->object);
            }
            free(handle);
            saq_gc_object_count -= 1;
            collected += 1;
            continue;
        }
        void *moved = saq_gc_arena_alloc(saq_gc_to, &saq_gc_to_used, handle->size);
        memcpy(moved, handle->object, (size_t)handle->size);
        handle->object = moved;
        handle->marked = 0;
        saq_gc_move_count += 1;
        cursor = &handle->next;
    }
    unsigned char *old_from = saq_gc_from;
    saq_gc_from = saq_gc_to;
    saq_gc_to = old_from;
    saq_gc_from_used = saq_gc_to_used;
    saq_gc_to_used = 0;
    return collected;
}

unsigned long long saq_gc_collect(void) {
    pthread_mutex_lock(&saq_gc_lock);
    unsigned long long collected = saq_gc_collect_locked();
    pthread_mutex_unlock(&saq_gc_lock);
    return collected;
}

static void *saq_gc_concurrent_entry(void *ignored) {
    (void)ignored;
    return (void *)(uintptr_t)saq_gc_collect();
}

unsigned long long saq_gc_collect_concurrent(void) {
    pthread_t thread;
    if (pthread_create(&thread, NULL, saq_gc_concurrent_entry, NULL) != 0) {
        return saq_gc_collect();
    }
    void *result = NULL;
    pthread_join(thread, &result);
    return (unsigned long long)(uintptr_t)result;
}

unsigned long long saq_gc_live(void) {
    pthread_mutex_lock(&saq_gc_lock);
    unsigned long long count = saq_gc_object_count;
    pthread_mutex_unlock(&saq_gc_lock);
    return count;
}

unsigned long long saq_gc_moves(void) {
    pthread_mutex_lock(&saq_gc_lock);
    unsigned long long count = saq_gc_move_count;
    pthread_mutex_unlock(&saq_gc_lock);
    return count;
}

char *saq_str_clone(const char *data, unsigned long long length) {
    char *copy = (char *)saq_alloc(length);
    if (length > 0) {
        memcpy(copy, data, (size_t)length);
    }
    return copy;
}

void saq_str_free(char *data) { saq_free(data); }

int saq_str_eq(const char *a, unsigned long long a_len, const char *b, unsigned long long b_len) {
    if (a_len != b_len) {
        return 0;
    }
    if (a_len == 0) {
        return 1;
    }
    return memcmp(a, b, (size_t)a_len) == 0;
}

int saq_str_cmp(const char *a, unsigned long long a_len, const char *b, unsigned long long b_len) {
    unsigned long long common = a_len < b_len ? a_len : b_len;
    int result = common == 0 ? 0 : memcmp(a, b, (size_t)common);
    if (result != 0) {
        return result;
    }
    if (a_len < b_len) {
        return -1;
    }
    if (a_len > b_len) {
        return 1;
    }
    return 0;
}

typedef void (*SaqDropFn)(void *value);

typedef struct SaqTask {
    int (*poll)(void *frame);
    void *frame;
    SaqDropFn drop_frame;
    void *result;
    unsigned long long result_size;
    SaqDropFn drop_result;
    int result_taken;
    int done;
    int cancelled;
    struct SaqTask *waiting;
} SaqTask;

SaqTask *saq_task_new(
    void *poll,
    void *frame,
    unsigned long long result_size,
    void *drop_frame,
    void *drop_result
) {
    SaqTask *task = (SaqTask *)saq_alloc_zeroed(sizeof(SaqTask));
    if (task == NULL) {
        fputs("saq task allocation failed\n", stderr);
        abort();
    }
    task->poll = (int (*)(void *))poll;
    task->frame = frame;
    task->drop_frame = (SaqDropFn)drop_frame;
    task->drop_result = (SaqDropFn)drop_result;
    task->result_size = result_size == 0 ? 1 : result_size;
    task->result = saq_alloc_zeroed(task->result_size);
    if (task->result == NULL) {
        fputs("saq task result allocation failed\n", stderr);
        abort();
    }
    return task;
}

void *saq_task_frame(SaqTask *task) { return task == NULL ? NULL : task->frame; }

int saq_task_cancelled(SaqTask *task) { return task != NULL && task->cancelled; }

void saq_task_complete(SaqTask *task, const void *result, unsigned long long size) {
    if (task == NULL) {
        return;
    }
    if (size > 0 && result != NULL) {
        if (size > task->result_size) {
            void *grown = realloc(task->result, (size_t)size);
            if (grown == NULL) {
                fputs("saq task result grow failed\n", stderr);
                abort();
            }
            task->result = grown;
            task->result_size = size;
        }
        memcpy(task->result, result, (size_t)size);
    }
    task->done = 1;
}

int saq_task_poll(SaqTask *task) {
    if (task == NULL || task->done || task->cancelled) {
        return 0;
    }
    int status = task->poll(task);
    if (status == 0) {
        task->done = 1;
    }
    return status;
}

void saq_task_wait(SaqTask *parent, SaqTask *child) {
    if (parent != NULL) {
        parent->waiting = child;
    }
}

void *saq_task_result(SaqTask *task) {
    if (task == NULL) {
        return NULL;
    }
    task->result_taken = 1;
    return task->result;
}

void saq_task_destroy(SaqTask *task) {
    if (task == NULL) {
        return;
    }
    task->waiting = NULL;
    if (task->frame != NULL) {
        saq_gc_unregister_frame(task->frame);
        if (task->drop_frame != NULL) {
            task->drop_frame(task->frame);
        }
        saq_free(task->frame);
        task->frame = NULL;
    }
    if (!task->result_taken && task->result != NULL && task->drop_result != NULL) {
        task->drop_result(task->result);
    }
    saq_free(task->result);
    saq_free(task);
}

void saq_task_cancel(SaqTask *task) {
    if (task == NULL || task->done) {
        return;
    }
    task->cancelled = 1;
    task->done = 1;
    if (task->waiting != NULL) {
        SaqTask *child = task->waiting;
        task->waiting = NULL;
        saq_task_cancel(child);
        saq_task_destroy(child);
    }
    if (task->frame != NULL) {
        saq_gc_unregister_frame(task->frame);
        if (task->drop_frame != NULL) {
            task->drop_frame(task->frame);
        }
        saq_free(task->frame);
        task->frame = NULL;
    }
}

static int saq_yield_poll(void *task_ptr) {
    SaqTask *task = (SaqTask *)task_ptr;
    int *polls = (int *)task->frame;
    if (polls == NULL) {
        return 0;
    }
    (*polls)++;
    return *polls > 1 ? 0 : 1;
}

SaqTask *saq_task_yield(void) {
    int *polls = (int *)saq_alloc_zeroed(sizeof(int));
    if (polls == NULL) {
        fputs("saq yield allocation failed\n", stderr);
        abort();
    }
    return saq_task_new((void *)saq_yield_poll, polls, 1, NULL, NULL);
}

void *saq_task_block_on(SaqTask *task) {
    if (task == NULL) {
        return NULL;
    }
    while (!task->done && !task->cancelled) {
        int status = saq_task_poll(task);
        if (status == 2 && task->waiting != NULL) {
            SaqTask *child = task->waiting;
            task->waiting = NULL;
            saq_task_block_on(child);
        } else if (status == 0) {
            break;
        }
    }
    return task->result;
}

// Runtime services used by the standard library.
int saq_read_line(char *buffer, unsigned long long capacity) {
    if (capacity == 0) {
        return 0;
    }
    if (fgets(buffer, (int)capacity, stdin) == NULL) {
        return 0;
    }
    size_t length = strlen(buffer);
    while (length > 0 && (buffer[length - 1] == '\n' || buffer[length - 1] == '\r')) {
        buffer[--length] = '\0';
    }
    return (int)length;
}

double saq_sqrt_f64(double value) { return __builtin_sqrt(value); }
float saq_sqrt_f32(float value) { return __builtin_sqrtf(value); }
double saq_floor_f64(double value) { return __builtin_floor(value); }
float saq_floor_f32(float value) { return __builtin_floorf(value); }
double saq_ceil_f64(double value) { return __builtin_ceil(value); }
float saq_ceil_f32(float value) { return __builtin_ceilf(value); }
double saq_fabs_f64(double value) { return __builtin_fabs(value); }
float saq_fabs_f32(float value) { return __builtin_fabsf(value); }
