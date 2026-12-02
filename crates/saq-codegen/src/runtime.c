// Saq runtime. This file is compiled with the host C compiler and linked into
// every native Saq program. Rc<T> uses reference counting; Gc<T> uses a small
// conservative mark-sweep collector with compiler-registered root slots. Async
// task handles remain opaque to the ABI.

#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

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

typedef struct SaqGcHeader {
    struct SaqGcHeader *next;
    unsigned long long size;
    SaqDropFn drop;
    int marked;
} SaqGcHeader;

static SaqGcHeader *saq_gc_head = NULL;
static unsigned long long saq_gc_object_count = 0;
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

void saq_gc_register_frame(void *frame, const unsigned long long *offsets, unsigned long long count) {
    if (frame == NULL || count == 0) {
        return;
    }
    SaqGcFrameRoots *entry = (SaqGcFrameRoots *)saq_alloc(sizeof(SaqGcFrameRoots));
    entry->frame = frame;
    entry->count = count;
    entry->offsets = (unsigned long long *)saq_alloc(sizeof(unsigned long long) * count);
    memcpy(entry->offsets, offsets, sizeof(unsigned long long) * count);
    entry->next = saq_gc_frames;
    saq_gc_frames = entry;
}

void saq_gc_unregister_frame(void *frame) {
    SaqGcFrameRoots **cursor = &saq_gc_frames;
    while (*cursor != NULL) {
        SaqGcFrameRoots *entry = *cursor;
        if (entry->frame == frame) {
            *cursor = entry->next;
            saq_free(entry->offsets);
            saq_free(entry);
            return;
        }
        cursor = &entry->next;
    }
}

void *saq_gc_new(unsigned long long size, void *drop, const void *value) {
    if (size == 0) {
        size = 1;
    }
    SaqGcHeader *header = (SaqGcHeader *)saq_alloc(sizeof(SaqGcHeader) + size);
    header->next = saq_gc_head;
    header->size = size;
    header->drop = (SaqDropFn)drop;
    header->marked = 0;
    saq_gc_head = header;
    saq_gc_object_count += 1;
    void *payload = (char *)header + sizeof(SaqGcHeader);
    if (value != NULL) {
        memcpy(payload, value, (size_t)size);
    }
    return payload;
}

unsigned long long saq_gc_mark(void) { return saq_gc_root_count; }

void saq_gc_root(void **slot) {
    if (saq_gc_root_count >= SAQ_GC_MAX_ROOTS) {
        fputs("saq GC root overflow\n", stderr);
        abort();
    }
    saq_gc_roots[saq_gc_root_count++] = slot;
}

void saq_gc_unroot_to(unsigned long long mark) {
    if (mark < saq_gc_root_count) {
        saq_gc_root_count = mark;
    }
}

static SaqGcHeader *saq_gc_find(void *payload) {
    for (SaqGcHeader *header = saq_gc_head; header != NULL; header = header->next) {
        if ((char *)header + sizeof(SaqGcHeader) == (char *)payload) {
            return header;
        }
    }
    return NULL;
}

static void saq_gc_mark_pointer(void *payload) {
    SaqGcHeader *header = saq_gc_find(payload);
    if (header == NULL || header->marked) {
        return;
    }
    header->marked = 1;
    unsigned char *start = (unsigned char *)payload;
    for (unsigned long long offset = 0; offset + sizeof(uintptr_t) <= header->size;
         offset += sizeof(uintptr_t)) {
        uintptr_t word = 0;
        memcpy(&word, start + offset, sizeof(word));
        if (word != 0) {
            saq_gc_mark_pointer((void *)word);
        }
    }
}

unsigned long long saq_gc_collect(void) {
    for (SaqGcHeader *header = saq_gc_head; header != NULL; header = header->next) {
        header->marked = 0;
    }
    for (unsigned long long index = 0; index < saq_gc_root_count; index++) {
        void **slot = saq_gc_roots[index];
        if (slot != NULL && *slot != NULL) {
            saq_gc_mark_pointer(*slot);
        }
    }
    for (SaqGcFrameRoots *entry = saq_gc_frames; entry != NULL; entry = entry->next) {
        for (unsigned long long index = 0; index < entry->count; index++) {
            void *slot = (char *)entry->frame + entry->offsets[index];
            void *payload = NULL;
            memcpy(&payload, slot, sizeof(payload));
            if (payload != NULL) {
                saq_gc_mark_pointer(payload);
            }
        }
    }
    unsigned long long collected = 0;
    SaqGcHeader **cursor = &saq_gc_head;
    while (*cursor != NULL) {
        SaqGcHeader *header = *cursor;
        if (header->marked) {
            cursor = &header->next;
            continue;
        }
        *cursor = header->next;
        void *payload = (char *)header + sizeof(SaqGcHeader);
        if (header->drop != NULL) {
            header->drop(payload);
        }
        saq_free(header);
        saq_gc_object_count -= 1;
        collected += 1;
    }
    return collected;
}

unsigned long long saq_gc_live(void) { return saq_gc_object_count; }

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
