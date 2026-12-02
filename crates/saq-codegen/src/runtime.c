// Saq runtime. This file is compiled with the host C compiler and linked into
// every native Saq program. It deliberately contains no GC: ownership handles
// deallocation and async task handles are opaque to the ABI.

#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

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
