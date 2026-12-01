// Saq runtime. This file is compiled with the host C compiler and linked into
// every native Saq program. It deliberately contains no GC: ownership handles
// deallocation and async task handles are opaque to the ABI.

#include <pthread.h>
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

void *saq_alloc(unsigned long long size) {
    if (size == 0) {
        size = 1;
    }
    void *pointer = malloc((size_t)size);
    if (pointer == NULL) {
        fputs("saq allocation failed\n", stderr);
        abort();
    }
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
    return pointer;
}

void saq_free(void *pointer) { free(pointer); }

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

typedef struct SaqTask {
    pthread_t thread;
    void *(*fn)(void *);
    void *arg;
    void *result;
    int done;
} SaqTask;

static void *saq_task_entry(void *raw) {
    SaqTask *task = (SaqTask *)raw;
    task->result = task->fn(task->arg);
    task->done = 1;
    return NULL;
}

SaqTask *saq_task_spawn(void *(*fn)(void *), void *arg) {
    SaqTask *task = (SaqTask *)calloc(1, sizeof(SaqTask));
    if (task == NULL) {
        fputs("saq task allocation failed\n", stderr);
        abort();
    }
    task->fn = fn;
    task->arg = arg;
    if (pthread_create(&task->thread, NULL, saq_task_entry, task) != 0) {
        fputs("saq task spawn failed\n", stderr);
        abort();
    }
    return task;
}

void *saq_task_await(SaqTask *task) {
    if (task == NULL) {
        return NULL;
    }
    pthread_join(task->thread, NULL);
    void *result = task->result;
    free(task);
    return result;
}

void saq_task_cancel(SaqTask *task) {
    if (task == NULL) {
        return;
    }
    pthread_cancel(task->thread);
    pthread_join(task->thread, NULL);
    free(task);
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
