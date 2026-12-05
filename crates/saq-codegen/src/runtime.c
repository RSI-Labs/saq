// Saq runtime. This file is compiled with the host C compiler and linked into
// every native Saq program. Rc<T> uses reference counting; Gc<T> uses a
// handle-indirected semispace collector with parallel marking, a short
// stop-the-world re-scan/evacuation, and compiler-registered root slots. Async
// task handles remain opaque to the ABI.

#include <stdint.h>
#include <stdatomic.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#if defined(_WIN32)
#include <windows.h>
#include <process.h>
#else
#include <unistd.h>
#if defined(__APPLE__)
#include <crt_externs.h>
#include <CommonCrypto/CommonDigest.h>
#include <CommonCrypto/CommonHMAC.h>
#endif
#include <dirent.h>
#include <dlfcn.h>
#include <sys/utsname.h>
#include <sys/stat.h>
#include <errno.h>
#include <zlib.h>
#include <sched.h>
#include <pthread.h>

typedef struct {
    void *ptr;
    long long len;
} SaqString;
#include <sys/wait.h>
#include <sys/mman.h>
#include <sys/socket.h>
#include <netdb.h>
#include <netinet/in.h>
#include <arpa/inet.h>
#include <ifaddrs.h>
#include <sys/types.h>
#include <net/if.h>
#include <fcntl.h>
#include <poll.h>
#include <time.h>
#if defined(__APPLE__)
#include <sandbox.h>
#include <Security/SecImportExport.h>
#include <Security/SecProtocolTypes.h>
#include <Security/SecTrust.h>
#include <Network/Network.h>
#endif
#endif

#if defined(_WIN32)
/* MSVC-target objects reference this symbol when floating point is enabled. */
__declspec(selectany) int _fltused = 1;

typedef SRWLOCK saq_mutex_t;
typedef CONDITION_VARIABLE saq_cond_t;
typedef HANDLE saq_thread_t;
#define SAQ_MUTEX_INITIALIZER SRWLOCK_INIT
#define SAQ_COND_INITIALIZER CONDITION_VARIABLE_INIT
#else
typedef pthread_mutex_t saq_mutex_t;
typedef pthread_cond_t saq_cond_t;
typedef pthread_t saq_thread_t;
#define SAQ_MUTEX_INITIALIZER PTHREAD_MUTEX_INITIALIZER
#define SAQ_COND_INITIALIZER PTHREAD_COND_INITIALIZER
#endif

static void saq_process_abort(void) {
    fflush(NULL);
    abort();
}

void saq_process_exit(int code) {
    fflush(NULL);
    exit(code);
}

#if defined(_WIN32)
static void saq_mutex_lock(saq_mutex_t *mutex) {
    AcquireSRWLockExclusive(mutex);
}

static void saq_mutex_unlock(saq_mutex_t *mutex) {
    ReleaseSRWLockExclusive(mutex);
}

static void saq_cond_wait(saq_cond_t *condition, saq_mutex_t *mutex) {
    SleepConditionVariableSRW(condition, mutex, INFINITE, 0);
}

static void saq_cond_signal(saq_cond_t *condition) {
    WakeConditionVariable(condition);
}

static void saq_cond_broadcast(saq_cond_t *condition) {
    WakeAllConditionVariable(condition);
}

static int saq_thread_create(
    saq_thread_t *thread,
    void *(*start)(void *),
    void *argument) {
    uintptr_t handle = _beginthreadex(
        NULL,
        0,
        (unsigned (__stdcall *)(void *))start,
        argument,
        0,
        NULL);
    if (handle == 0) {
        return -1;
    }
    *thread = (HANDLE)handle;
    return 0;
}

static int saq_thread_join(saq_thread_t thread, void **result) {
    DWORD wait = WaitForSingleObject(thread, INFINITE);
    if (wait != WAIT_OBJECT_0) {
        CloseHandle(thread);
        return -1;
    }
    if (result != NULL) {
        DWORD code = 0;
        GetExitCodeThread(thread, &code);
        /* Worker results are small counters; pointer-sized results are not
         * part of the runtime threading contract. */
        *result = (void *)(uintptr_t)code;
    }
    CloseHandle(thread);
    return 0;
}

static int saq_os_processor_count(void) {
    SYSTEM_INFO info;
    GetSystemInfo(&info);
    return info.dwNumberOfProcessors > 0 ? (int)info.dwNumberOfProcessors : 2;
}

static void saq_os_yield(void) {
    if (!SwitchToThread()) {
        Sleep(0);
    }
}

static void saq_os_sleep_ms(unsigned milliseconds) {
    Sleep((DWORD)milliseconds);
}

#else
static void saq_mutex_lock(saq_mutex_t *mutex) {
    pthread_mutex_lock(mutex);
}

static void saq_mutex_unlock(saq_mutex_t *mutex) {
    pthread_mutex_unlock(mutex);
}

static void saq_cond_wait(saq_cond_t *condition, saq_mutex_t *mutex) {
    pthread_cond_wait(condition, mutex);
}

static void saq_cond_signal(saq_cond_t *condition) {
    pthread_cond_signal(condition);
}

static void saq_cond_broadcast(saq_cond_t *condition) {
    pthread_cond_broadcast(condition);
}

static int saq_thread_create(
    saq_thread_t *thread,
    void *(*start)(void *),
    void *argument) {
    return pthread_create(thread, NULL, start, argument);
}

static int saq_thread_join(saq_thread_t thread, void **result) {
    return pthread_join(thread, result);
}

static int saq_os_processor_count(void) {
    long processors = sysconf(_SC_NPROCESSORS_ONLN);
    return processors > 0 ? (int)processors : 2;
}

static void saq_os_yield(void) {
    sched_yield();
}

static void saq_os_sleep_ms(unsigned milliseconds) {
    struct timespec duration;
    duration.tv_sec = (time_t)(milliseconds / 1000);
    duration.tv_nsec = (long)(milliseconds % 1000) * 1000000L;
    nanosleep(&duration, NULL);
}
#endif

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
    saq_process_abort();
}

void saq_contract_fail(const char *message, unsigned long long length) {
    fflush(stdout);
    fputs("saq contract violation: ", stderr);
    if (message != NULL && length > 0) {
        fwrite(message, 1, (size_t)length, stderr);
    }
    fputc('\n', stderr);
    saq_process_abort();
}

void saq_bounds_fail(const char *message, unsigned long long length) {
    fflush(stdout);
    fputs("saq index out of bounds: ", stderr);
    if (message != NULL && length > 0) {
        fwrite(message, 1, (size_t)length, stderr);
    }
    fputc('\n', stderr);
    saq_process_abort();
}

void saq_div_zero(void) {
    fflush(stdout);
    fputs("saq division by zero\n", stderr);
    saq_process_abort();
}

void saq_assert_fail(const char *message, unsigned long long length) {
    fflush(stdout);
    fputs("saq assertion failed: ", stderr);
    if (message != NULL && length > 0) {
        fwrite(message, 1, (size_t)length, stderr);
    }
    fputc('\n', stderr);
    saq_process_abort();
}

static long long saq_live_alloc_count = 0;

void *saq_alloc(unsigned long long size) {
    if (size == 0) {
        size = 1;
    }
    void *pointer = malloc((size_t)size);
    if (pointer == NULL) {
        fputs("saq allocation failed\n", stderr);
        saq_process_abort();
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
        saq_process_abort();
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

/* -------------------------------------------------------------- vtables */

typedef struct SaqVtableRemap {
    void **source;
    unsigned long long key;
    unsigned long long count;
    void **mapped;
    struct SaqVtableRemap *next;
} SaqVtableRemap;

static SaqVtableRemap *saq_vtable_remaps = NULL;
static saq_mutex_t saq_vtable_lock = SAQ_MUTEX_INITIALIZER;

/* Non-contiguous trait-set upcasts need a target vtable whose slots are
 * reordered from the source vtable. The number of (concrete self type, target
 * trait set) pairs is bounded by the program, so mappings are cached for the
 * process lifetime. */
void **saq_vtable_remap(
    void **source,
    unsigned long long key,
    const unsigned long long *indices,
    unsigned long long count) {
    if (source == NULL || count == 0) {
        return source;
    }
    saq_mutex_lock(&saq_vtable_lock);
    for (SaqVtableRemap *entry = saq_vtable_remaps; entry != NULL; entry = entry->next) {
        if (entry->source == source && entry->key == key && entry->count == count) {
            void **mapped = entry->mapped;
            saq_mutex_unlock(&saq_vtable_lock);
            return mapped;
        }
    }
    void **mapped = (void **)malloc(sizeof(void *) * count);
    SaqVtableRemap *entry = (SaqVtableRemap *)malloc(sizeof(SaqVtableRemap));
    if (mapped == NULL || entry == NULL) {
        fputs("saq vtable remap allocation failed\n", stderr);
        saq_process_abort();
    }
    for (unsigned long long index = 0; index < count; index += 1) {
        mapped[index] = source[indices[index]];
    }
    entry->source = source;
    entry->key = key;
    entry->count = count;
    entry->mapped = mapped;
    entry->next = saq_vtable_remaps;
    saq_vtable_remaps = entry;
    saq_mutex_unlock(&saq_vtable_lock);
    return mapped;
}

/* ---------------------------------------------------------------- Gc<T> */

typedef struct SaqGcHandle {
    void *object;
    unsigned long long size;
    SaqDropFn drop;
    _Atomic int marked;
    struct SaqGcHandle *next;
} SaqGcHandle;

typedef struct SaqGcIndex {
    SaqGcHandle **slots;
    size_t capacity;
} SaqGcIndex;

static SaqGcHandle *saq_gc_handles = NULL;
static unsigned long long saq_gc_object_count = 0;
static unsigned long long saq_gc_move_count = 0;
static unsigned char *saq_gc_from = NULL;
static unsigned char *saq_gc_to = NULL;
static unsigned long long saq_gc_from_used = 0;
static unsigned long long saq_gc_to_used = 0;
#define SAQ_GC_ARENA_CAPACITY (4ULL * 1024ULL * 1024ULL)
#define SAQ_GC_MAX_ROOTS 4096
#define SAQ_GC_MAX_MARKERS 8
#define SAQ_GC_MARK_QUEUE_INITIAL 1024

static void **saq_gc_roots[SAQ_GC_MAX_ROOTS];
static unsigned long long saq_gc_root_count = 0;

typedef struct SaqGcFrameRoots {
    void *frame;
    unsigned long long count;
    unsigned long long *offsets;
    struct SaqGcFrameRoots *next;
} SaqGcFrameRoots;

static SaqGcFrameRoots *saq_gc_frames = NULL;

/* `saq_gc_lock` protects the mutator-visible heap (handles, roots, arenas).
 * The parallel marker only needs `saq_gc_mark_lock` and an immutable handle
 * index; the final re-scan/evacuation takes `saq_gc_lock` again. */
static saq_mutex_t saq_gc_lock = SAQ_MUTEX_INITIALIZER;
static saq_cond_t saq_gc_collection_done = SAQ_COND_INITIALIZER;
static int saq_gc_collecting = 0;

static SaqGcIndex saq_gc_index = { NULL, 0 };
static SaqGcHandle **saq_gc_mark_queue = NULL;
static size_t saq_gc_mark_head = 0;
static size_t saq_gc_mark_tail = 0;
static size_t saq_gc_mark_capacity = 0;
static size_t saq_gc_mark_pending = 0;
static saq_mutex_t saq_gc_mark_lock = SAQ_MUTEX_INITIALIZER;
static saq_cond_t saq_gc_mark_cond = SAQ_COND_INITIALIZER;
static _Atomic unsigned long long saq_gc_parallel_collection_count = 0;

static size_t saq_gc_hash_pointer(const void *pointer) {
    uintptr_t value = (uintptr_t)pointer;
    value ^= value >> 33;
    value *= (uintptr_t)0xff51afd7ed558ccdULL;
    value ^= value >> 33;
    value *= (uintptr_t)0xc4ceb9fe1a85ec53ULL;
    value ^= value >> 33;
    return (size_t)value;
}

static void saq_gc_index_build(SaqGcIndex *index, SaqGcHandle *handles) {
    size_t count = 0;
    for (SaqGcHandle *handle = handles; handle != NULL; handle = handle->next) {
        count += 1;
    }
    size_t capacity = 16;
    while (capacity < count * 2 + 16) {
        capacity <<= 1;
    }
    SaqGcHandle **slots = (SaqGcHandle **)calloc(capacity, sizeof(SaqGcHandle *));
    if (slots == NULL) {
        fputs("saq GC index allocation failed\n", stderr);
        saq_process_abort();
    }
    for (SaqGcHandle *handle = handles; handle != NULL; handle = handle->next) {
        size_t slot = saq_gc_hash_pointer(handle) & (capacity - 1);
        while (slots[slot] != NULL && slots[slot] != handle) {
            slot = (slot + 1) & (capacity - 1);
        }
        slots[slot] = handle;
    }
    index->slots = slots;
    index->capacity = capacity;
}

static void saq_gc_index_rebuild_locked(void) {
    SaqGcIndex next = { NULL, 0 };
    saq_gc_index_build(&next, saq_gc_handles);
    free(saq_gc_index.slots);
    saq_gc_index = next;
}

static SaqGcHandle *saq_gc_index_lookup(const SaqGcIndex *index, const void *candidate) {
    if (index->capacity == 0 || candidate == NULL) {
        return NULL;
    }
    size_t mask = index->capacity - 1;
    size_t slot = saq_gc_hash_pointer(candidate) & mask;
    for (size_t probe = 0; probe < index->capacity; probe += 1) {
        SaqGcHandle *handle = index->slots[slot];
        if (handle == NULL) {
            return NULL;
        }
        if ((const void *)handle == candidate) {
            return handle;
        }
        slot = (slot + 1) & mask;
    }
    return NULL;
}

static void saq_gc_mark_queue_ensure_locked(void) {
    if (saq_gc_mark_capacity == 0) {
        saq_gc_mark_capacity = SAQ_GC_MARK_QUEUE_INITIAL;
        saq_gc_mark_queue =
            (SaqGcHandle **)malloc(saq_gc_mark_capacity * sizeof(SaqGcHandle *));
        if (saq_gc_mark_queue == NULL) {
            fputs("saq GC mark queue allocation failed\n", stderr);
            saq_process_abort();
        }
    }
}

static void saq_gc_mark_enqueue_locked(SaqGcHandle *handle) {
    saq_gc_mark_queue_ensure_locked();
    if (saq_gc_mark_tail == saq_gc_mark_capacity) {
        if (saq_gc_mark_head > 0) {
            memmove(
                saq_gc_mark_queue,
                saq_gc_mark_queue + saq_gc_mark_head,
                (saq_gc_mark_tail - saq_gc_mark_head) * sizeof(SaqGcHandle *));
            saq_gc_mark_tail -= saq_gc_mark_head;
            saq_gc_mark_head = 0;
        }
        if (saq_gc_mark_tail == saq_gc_mark_capacity) {
            size_t next_capacity = saq_gc_mark_capacity * 2;
            SaqGcHandle **next_queue = (SaqGcHandle **)realloc(
                saq_gc_mark_queue, next_capacity * sizeof(SaqGcHandle *));
            if (next_queue == NULL) {
                fputs("saq GC mark queue growth failed\n", stderr);
                saq_process_abort();
            }
            saq_gc_mark_queue = next_queue;
            saq_gc_mark_capacity = next_capacity;
        }
    }
    saq_gc_mark_queue[saq_gc_mark_tail++] = handle;
    saq_gc_mark_pending += 1;
}

static void saq_gc_mark_push(SaqGcHandle *handle) {
    saq_mutex_lock(&saq_gc_mark_lock);
    saq_gc_mark_enqueue_locked(handle);
    saq_cond_signal(&saq_gc_mark_cond);
    saq_mutex_unlock(&saq_gc_mark_lock);
}

static void saq_gc_scan_handle(SaqGcHandle *handle) {
    unsigned char *start = (unsigned char *)handle->object;
    for (unsigned long long offset = 0; offset + sizeof(uintptr_t) <= handle->size;
         offset += sizeof(uintptr_t)) {
        uintptr_t word = __atomic_load_n((uintptr_t *)(start + offset), __ATOMIC_ACQUIRE);
        if (word == 0) {
            continue;
        }
        SaqGcHandle *nested = saq_gc_index_lookup(&saq_gc_index, (const void *)word);
        if (nested != NULL &&
            atomic_exchange_explicit(&nested->marked, 1, memory_order_acq_rel) == 0) {
            saq_gc_mark_push(nested);
        }
    }
}

static int saq_gc_marker_take(SaqGcHandle **out) {
    saq_mutex_lock(&saq_gc_mark_lock);
    while (saq_gc_mark_head == saq_gc_mark_tail && saq_gc_mark_pending > 0) {
        saq_cond_wait(&saq_gc_mark_cond, &saq_gc_mark_lock);
    }
    if (saq_gc_mark_pending == 0) {
        saq_mutex_unlock(&saq_gc_mark_lock);
        return 0;
    }
    *out = saq_gc_mark_queue[saq_gc_mark_head++];
    saq_mutex_unlock(&saq_gc_mark_lock);
    return 1;
}

static void saq_gc_marker_finish_one(void) {
    saq_mutex_lock(&saq_gc_mark_lock);
    if (saq_gc_mark_pending > 0) {
        saq_gc_mark_pending -= 1;
    }
    if (saq_gc_mark_pending == 0) {
        saq_cond_broadcast(&saq_gc_mark_cond);
    }
    saq_mutex_unlock(&saq_gc_mark_lock);
}

static void saq_gc_marker_drain(void) {
    SaqGcHandle *handle = NULL;
    while (saq_gc_marker_take(&handle)) {
        saq_gc_scan_handle(handle);
        saq_gc_marker_finish_one();
    }
}

static void *saq_gc_marker_worker(void *ignored) {
    (void)ignored;
    saq_gc_marker_drain();
    return NULL;
}

static void saq_gc_visit_candidate_locked(SaqGcHandle *handle) {
    if (handle != NULL &&
        atomic_exchange_explicit(&handle->marked, 1, memory_order_acq_rel) == 0) {
        saq_gc_mark_enqueue_locked(handle);
    }
}

static void saq_gc_mark_roots_locked(void) {
    saq_mutex_lock(&saq_gc_mark_lock);
    for (unsigned long long index = 0; index < saq_gc_root_count; index += 1) {
        void **slot = saq_gc_roots[index];
        if (slot == NULL) {
            continue;
        }
        void *value = __atomic_load_n(slot, __ATOMIC_ACQUIRE);
        if (value != NULL) {
            saq_gc_visit_candidate_locked(saq_gc_index_lookup(&saq_gc_index, value));
        }
    }
    for (SaqGcFrameRoots *entry = saq_gc_frames; entry != NULL; entry = entry->next) {
        for (unsigned long long index = 0; index < entry->count; index += 1) {
            void **slot = (void **)((char *)entry->frame + entry->offsets[index]);
            void *value = __atomic_load_n(slot, __ATOMIC_ACQUIRE);
            if (value != NULL) {
                saq_gc_visit_candidate_locked(saq_gc_index_lookup(&saq_gc_index, value));
            }
        }
    }
    saq_mutex_unlock(&saq_gc_mark_lock);
}

static int saq_gc_marker_count(void) {
    const char *configured = getenv("SAQ_GC_MARKERS");
    int count = configured != NULL ? atoi(configured) : 0;
    if (count <= 0) {
        count = saq_os_processor_count();
    }
    if (count < 1) {
        count = 1;
    }
    if (count > SAQ_GC_MAX_MARKERS) {
        count = SAQ_GC_MAX_MARKERS;
    }
    return count;
}

unsigned long long saq_gc_markers(void) {
    return (unsigned long long)saq_gc_marker_count();
}

unsigned long long saq_gc_parallel_collections(void) {
    return atomic_load_explicit(&saq_gc_parallel_collection_count, memory_order_relaxed);
}

static void saq_gc_ensure_arenas(void) {
    if (saq_gc_from == NULL) {
        saq_gc_from = (unsigned char *)malloc(SAQ_GC_ARENA_CAPACITY);
        saq_gc_to = (unsigned char *)malloc(SAQ_GC_ARENA_CAPACITY);
        if (saq_gc_from == NULL || saq_gc_to == NULL) {
            fputs("saq GC arena allocation failed\n", stderr);
            saq_process_abort();
        }
    }
}

static void *saq_gc_arena_alloc(
    unsigned char *arena,
    unsigned long long *used,
    unsigned long long size) {
    unsigned long long aligned = (size + 15ULL) & ~15ULL;
    if (*used + aligned > SAQ_GC_ARENA_CAPACITY) {
        fputs("saq GC arena exhausted\n", stderr);
        saq_process_abort();
    }
    void *pointer = arena + *used;
    *used += aligned;
    return pointer;
}

void saq_gc_register_frame(
    void *frame,
    const unsigned long long *offsets,
    unsigned long long count) {
    if (frame == NULL || count == 0) {
        return;
    }
    saq_mutex_lock(&saq_gc_lock);
    SaqGcFrameRoots *entry = (SaqGcFrameRoots *)malloc(sizeof(SaqGcFrameRoots));
    if (entry == NULL) {
        saq_process_abort();
    }
    entry->frame = frame;
    entry->count = count;
    entry->offsets = (unsigned long long *)malloc(sizeof(unsigned long long) * count);
    if (entry->offsets == NULL) {
        saq_process_abort();
    }
    memcpy(entry->offsets, offsets, sizeof(unsigned long long) * count);
    entry->next = saq_gc_frames;
    saq_gc_frames = entry;
    saq_mutex_unlock(&saq_gc_lock);
}

void saq_gc_unregister_frame(void *frame) {
    saq_mutex_lock(&saq_gc_lock);
    SaqGcFrameRoots **cursor = &saq_gc_frames;
    while (*cursor != NULL) {
        SaqGcFrameRoots *entry = *cursor;
        if (entry->frame == frame) {
            *cursor = entry->next;
            free(entry->offsets);
            free(entry);
            saq_mutex_unlock(&saq_gc_lock);
            return;
        }
        cursor = &entry->next;
    }
    saq_mutex_unlock(&saq_gc_lock);
}

void *saq_gc_new(unsigned long long size, void *drop, const void *value) {
    if (size == 0) {
        size = 1;
    }
    saq_mutex_lock(&saq_gc_lock);
    saq_gc_ensure_arenas();
    void *payload = saq_gc_arena_alloc(saq_gc_from, &saq_gc_from_used, size);
    if (value != NULL) {
        memcpy(payload, value, (size_t)size);
    }
    SaqGcHandle *handle = (SaqGcHandle *)malloc(sizeof(SaqGcHandle));
    if (handle == NULL) {
        saq_process_abort();
    }
    handle->object = payload;
    handle->size = size;
    handle->drop = (SaqDropFn)drop;
    atomic_store_explicit(&handle->marked, 0, memory_order_relaxed);
    handle->next = saq_gc_handles;
    saq_gc_handles = handle;
    saq_gc_object_count += 1;
    if (saq_gc_collecting) {
        /* Allocations made while marking are implicitly live this cycle. */
        atomic_store_explicit(&handle->marked, 1, memory_order_release);
        saq_gc_mark_push(handle);
    }
    saq_mutex_unlock(&saq_gc_lock);
    return handle;
}

void *saq_gc_get(void *handle) {
    if (handle == NULL) {
        return NULL;
    }
    saq_mutex_lock(&saq_gc_lock);
    void *object = ((SaqGcHandle *)handle)->object;
    saq_mutex_unlock(&saq_gc_lock);
    return object;
}

unsigned long long saq_gc_mark(void) {
    saq_mutex_lock(&saq_gc_lock);
    unsigned long long mark = saq_gc_root_count;
    saq_mutex_unlock(&saq_gc_lock);
    return mark;
}

void saq_gc_root(void **slot) {
    saq_mutex_lock(&saq_gc_lock);
    if (saq_gc_root_count >= SAQ_GC_MAX_ROOTS) {
        fputs("saq GC root overflow\n", stderr);
        saq_process_abort();
    }
    saq_gc_roots[saq_gc_root_count++] = slot;
    saq_mutex_unlock(&saq_gc_lock);
}

void saq_gc_unregister_root(void **slot) {
    saq_mutex_lock(&saq_gc_lock);
    for (unsigned long long index = 0; index < saq_gc_root_count; index += 1) {
        if (saq_gc_roots[index] == slot) {
            memmove(
                &saq_gc_roots[index],
                &saq_gc_roots[index + 1],
                (saq_gc_root_count - index - 1) * sizeof(void **));
            saq_gc_root_count -= 1;
            break;
        }
    }
    saq_mutex_unlock(&saq_gc_lock);
}

void saq_gc_store_root(void **slot, void *handle) {
    saq_mutex_lock(&saq_gc_lock);
    __atomic_store_n(slot, handle, __ATOMIC_RELEASE);
    saq_mutex_unlock(&saq_gc_lock);
}

void saq_gc_unroot_to(unsigned long long mark) {
    saq_mutex_lock(&saq_gc_lock);
    if (mark < saq_gc_root_count) {
        saq_gc_root_count = mark;
    }
    saq_mutex_unlock(&saq_gc_lock);
}

static unsigned long long saq_gc_collect_locked(void) {
    /* Reached only with the world stopped and the final handle index built. */
    saq_gc_to_used = 0;
    unsigned long long collected = 0;
    SaqGcHandle **cursor = &saq_gc_handles;
    while (*cursor != NULL) {
        SaqGcHandle *handle = *cursor;
        if (atomic_load_explicit(&handle->marked, memory_order_acquire) == 0) {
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
        atomic_store_explicit(&handle->marked, 0, memory_order_relaxed);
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
    saq_mutex_lock(&saq_gc_lock);
    while (saq_gc_collecting) {
        saq_cond_wait(&saq_gc_collection_done, &saq_gc_lock);
    }
    saq_gc_collecting = 1;
    saq_gc_ensure_arenas();

    for (SaqGcHandle *handle = saq_gc_handles; handle != NULL; handle = handle->next) {
        atomic_store_explicit(&handle->marked, 0, memory_order_relaxed);
    }
    saq_gc_index_rebuild_locked();
    saq_mutex_lock(&saq_gc_mark_lock);
    saq_gc_mark_head = 0;
    saq_gc_mark_tail = 0;
    saq_gc_mark_pending = 0;
    saq_gc_mark_queue_ensure_locked();
    saq_mutex_unlock(&saq_gc_mark_lock);
    saq_gc_mark_roots_locked();
    saq_mutex_unlock(&saq_gc_lock);

    int marker_count = saq_gc_marker_count();
    saq_thread_t workers[SAQ_GC_MAX_MARKERS];
    int started = 0;
    for (int index = 1; index < marker_count; index += 1) {
        if (saq_thread_create(&workers[started], saq_gc_marker_worker, NULL) == 0) {
            started += 1;
        }
    }
    if (started > 0) {
        atomic_fetch_add_explicit(&saq_gc_parallel_collection_count, 1, memory_order_relaxed);
    }
    saq_gc_marker_drain();
    for (int index = 0; index < started; index += 1) {
        saq_thread_join(workers[index], NULL);
    }

    /* Final stop-the-world re-scan: mutators may have added references while
     * the parallel marker was running, so rebuild the index including new
     * handles and walk every marked object plus current roots again. */
    saq_mutex_lock(&saq_gc_lock);
    saq_gc_index_rebuild_locked();
    saq_mutex_lock(&saq_gc_mark_lock);
    saq_gc_mark_head = 0;
    saq_gc_mark_tail = 0;
    saq_gc_mark_pending = 0;
    for (SaqGcHandle *handle = saq_gc_handles; handle != NULL; handle = handle->next) {
        if (atomic_load_explicit(&handle->marked, memory_order_acquire) != 0) {
            saq_gc_mark_enqueue_locked(handle);
        }
    }
    saq_mutex_unlock(&saq_gc_mark_lock);
    saq_gc_mark_roots_locked();
    for (;;) {
        saq_mutex_lock(&saq_gc_mark_lock);
        if (saq_gc_mark_head == saq_gc_mark_tail) {
            saq_mutex_unlock(&saq_gc_mark_lock);
            break;
        }
        SaqGcHandle *handle = saq_gc_mark_queue[saq_gc_mark_head++];
        saq_mutex_unlock(&saq_gc_mark_lock);
        saq_gc_scan_handle(handle);
    }

    unsigned long long collected = saq_gc_collect_locked();
    saq_mutex_lock(&saq_gc_mark_lock);
    saq_gc_mark_head = 0;
    saq_gc_mark_tail = 0;
    saq_gc_mark_pending = 0;
    saq_mutex_unlock(&saq_gc_mark_lock);
    free(saq_gc_index.slots);
    saq_gc_index.slots = NULL;
    saq_gc_index.capacity = 0;
    saq_gc_collecting = 0;
    saq_cond_broadcast(&saq_gc_collection_done);
    saq_mutex_unlock(&saq_gc_lock);
    return collected;
}

static void *saq_gc_concurrent_entry(void *ignored) {
    (void)ignored;
    return (void *)(uintptr_t)saq_gc_collect();
}

unsigned long long saq_gc_collect_concurrent(void) {
    saq_thread_t thread;
    if (saq_thread_create(&thread, saq_gc_concurrent_entry, NULL) != 0) {
        return saq_gc_collect();
    }
    void *result = NULL;
    saq_thread_join(thread, &result);
    return (unsigned long long)(uintptr_t)result;
}

unsigned long long saq_gc_live(void) {
    saq_mutex_lock(&saq_gc_lock);
    unsigned long long count = saq_gc_object_count;
    saq_mutex_unlock(&saq_gc_lock);
    return count;
}

unsigned long long saq_gc_moves(void) {
    saq_mutex_lock(&saq_gc_lock);
    unsigned long long count = saq_gc_move_count;
    saq_mutex_unlock(&saq_gc_lock);
    return count;
}

typedef struct SaqGcStressWorker {
    unsigned long long id;
    unsigned long long iterations;
    _Atomic unsigned long long *completed;
} SaqGcStressWorker;

static void *saq_gc_stress_worker(void *argument) {
    SaqGcStressWorker *worker = (SaqGcStressWorker *)argument;
    void *slot = NULL;
    saq_gc_root(&slot);
    for (unsigned long long index = 0; index < worker->iterations; index += 1) {
        unsigned long long value = worker->id * 1000003ULL + index;
        void *child = saq_gc_new(sizeof(value), NULL, &value);
        void *payload[2];
        payload[0] = child;
        payload[1] = (void *)(uintptr_t)index;
        void *parent = saq_gc_new(sizeof(payload), NULL, payload);
        saq_gc_store_root(&slot, parent);
        if ((index & 63ULL) == 0) {
            saq_os_yield();
        }
    }
    saq_gc_unregister_root(&slot);
    atomic_fetch_add_explicit(worker->completed, 1, memory_order_release);
    return NULL;
}

unsigned long long saq_gc_stress(unsigned long long threads, unsigned long long iterations) {
    if (threads == 0) {
        threads = 1;
    }
    if (threads > 16) {
        threads = 16;
    }
    if (iterations == 0) {
        iterations = 1;
    }
    _Atomic unsigned long long completed;
    atomic_init(&completed, 0);
    SaqGcStressWorker *workers =
        (SaqGcStressWorker *)calloc((size_t)threads, sizeof(SaqGcStressWorker));
    saq_thread_t *ids = (saq_thread_t *)calloc((size_t)threads, sizeof(saq_thread_t));
    if (workers == NULL || ids == NULL) {
        saq_process_abort();
    }
    unsigned long long started = 0;
    for (unsigned long long index = 0; index < threads; index += 1) {
        workers[index].id = index;
        workers[index].iterations = iterations;
        workers[index].completed = &completed;
        if (saq_thread_create(&ids[started], saq_gc_stress_worker, &workers[index]) == 0) {
            started += 1;
        }
    }
    if (started > 0) {
        saq_gc_collect();
    }
    while (started > 0 &&
           atomic_load_explicit(&completed, memory_order_acquire) < started) {
        saq_gc_collect();
        saq_os_yield();
    }
    for (unsigned long long index = 0; index < started; index += 1) {
        saq_thread_join(ids[index], NULL);
    }
    saq_gc_collect();
    saq_gc_collect();
    free(ids);
    free(workers);
    return started * iterations;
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
        saq_process_abort();
    }
    task->poll = (int (*)(void *))poll;
    task->frame = frame;
    task->drop_frame = (SaqDropFn)drop_frame;
    task->drop_result = (SaqDropFn)drop_result;
    task->result_size = result_size == 0 ? 1 : result_size;
    task->result = saq_alloc_zeroed(task->result_size);
    if (task->result == NULL) {
        fputs("saq task result allocation failed\n", stderr);
        saq_process_abort();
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
                saq_process_abort();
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
        saq_process_abort();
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


static char *saq_path_copy(const char *path, unsigned long long length) {
    char *copy = (char *)malloc((size_t)length + 1);
    if (copy == NULL) {
        return NULL;
    }
    if (length > 0) {
        memcpy(copy, path, (size_t)length);
    }
    copy[length] = '\0';
    return copy;
}

char *saq_file_read(const char *path, unsigned long long path_len, unsigned long long *out_len) {
    *out_len = 0;
    char *name = saq_path_copy(path, path_len);
    if (name == NULL) {
        return NULL;
    }
    FILE *file = fopen(name, "rb");
    free(name);
    if (file == NULL) {
        return NULL;
    }
    if (fseek(file, 0, SEEK_END) != 0) {
        fclose(file);
        return NULL;
    }
    long size = ftell(file);
    if (size < 0 || fseek(file, 0, SEEK_SET) != 0) {
        fclose(file);
        return NULL;
    }
    char *data = (char *)saq_alloc((unsigned long long)size > 0 ? (unsigned long long)size : 1);
    size_t read = fread(data, 1, (size_t)size, file);
    fclose(file);
    if (read != (size_t)size) {
        saq_free(data);
        return NULL;
    }
    *out_len = (unsigned long long)size;
    return data;
}

int saq_file_write(const char *path, unsigned long long path_len, const char *data, unsigned long long data_len) {
    char *name = saq_path_copy(path, path_len);
    if (name == NULL) {
        return 0;
    }
    FILE *file = fopen(name, "wb");
    free(name);
    if (file == NULL) {
        return 0;
    }
    size_t written = fwrite(data, 1, (size_t)data_len, file);
    int ok = fclose(file) == 0 && written == (size_t)data_len;
    return ok;
}

int saq_file_exists(const char *path, unsigned long long path_len) {
    char *name = saq_path_copy(path, path_len);
    if (name == NULL) {
        return 0;
    }
    FILE *file = fopen(name, "rb");
    free(name);
    if (file == NULL) {
        return 0;
    }
    fclose(file);
    return 1;
}


typedef struct SaqFsCapability {
    char *root;
} SaqFsCapability;

void *saq_std_fs_capability(const char *root, unsigned long long length) {
    SaqFsCapability *capability = (SaqFsCapability *)calloc(1, sizeof(SaqFsCapability));
    if (capability == NULL) {
        return NULL;
    }
    while (length > 0 && root[length - 1] == '/') {
        length -= 1;
    }
    capability->root = saq_path_copy(root, length);
    if (capability->root == NULL) {
        free(capability);
        return NULL;
    }
    return capability;
}

static int saq_path_is_within_root(const char *root, const char *path) {
    size_t root_len = strlen(root);
    if (strstr(path, "..") != NULL) {
        return 0;
    }
    if (path[0] == '/') {
        if (strncmp(path, root, root_len) != 0) {
            return 0;
        }
        return path[root_len] == '\0' || path[root_len] == '/';
    }
    return 1;
}

static char *saq_fs_full_path(SaqFsCapability *capability, const char *path) {
    if (capability == NULL || capability->root == NULL) {
        return NULL;
    }
    if (!saq_path_is_within_root(capability->root, path)) {
        return NULL;
    }
    if (path[0] == '/') {
        return saq_path_copy(path, strlen(path));
    }
    size_t root_len = strlen(capability->root);
    size_t path_len = strlen(path);
    char *full = (char *)malloc(root_len + path_len + 2);
    if (full == NULL) {
        return NULL;
    }
    memcpy(full, capability->root, root_len);
    full[root_len] = '/';
    memcpy(full + root_len + 1, path, path_len + 1);
    return full;
}

int saq_std_fs_allowed(void *raw, const char *path, unsigned long long length) {
    SaqFsCapability *capability = (SaqFsCapability *)raw;
    if (capability == NULL) {
        return 0;
    }
    char *name = saq_path_copy(path, length);
    if (name == NULL) {
        return 0;
    }
    int allowed = saq_path_is_within_root(capability->root, name);
    free(name);
    return allowed;
}

char *saq_std_fs_read(void *raw, const char *path, unsigned long long length, unsigned long long *out_len) {
    *out_len = 0;
    SaqFsCapability *capability = (SaqFsCapability *)raw;
    char *name = saq_path_copy(path, length);
    if (name == NULL) {
        return NULL;
    }
    char *full = saq_fs_full_path(capability, name);
    free(name);
    if (full == NULL) {
        return NULL;
    }
    char *data = saq_file_read(full, strlen(full), out_len);
    free(full);
    return data;
}

int saq_std_fs_write(void *raw, const char *path, unsigned long long length, const char *data, unsigned long long data_len) {
    SaqFsCapability *capability = (SaqFsCapability *)raw;
    char *name = saq_path_copy(path, length);
    if (name == NULL) {
        return 0;
    }
    char *full = saq_fs_full_path(capability, name);
    free(name);
    if (full == NULL) {
        return 0;
    }
    int ok = saq_file_write(full, strlen(full), data, data_len);
    free(full);
    return ok;
}

void saq_std_fs_close(void *raw) {
    SaqFsCapability *capability = (SaqFsCapability *)raw;
    if (capability != NULL) {
        free(capability->root);
        free(capability);
    }
}

#if !defined(_WIN32)
typedef struct SaqThreadHandle {
    pthread_t thread;
    long long (*function)(void);
    long long result;
    long long id;
} SaqThreadHandle;

static void *saq_thread_entry(void *argument) {
    SaqThreadHandle *handle = (SaqThreadHandle *)argument;
    handle->id = (long long)(uintptr_t)pthread_self();
    handle->result = handle->function();
    return NULL;
}

void *saq_std_thread_spawn(void *function) {
    if (function == NULL) {
        return NULL;
    }
    SaqThreadHandle *handle = (SaqThreadHandle *)calloc(1, sizeof(SaqThreadHandle));
    if (handle == NULL) {
        return NULL;
    }
    handle->function = (long long (*)(void))function;
    if (pthread_create(&handle->thread, NULL, saq_thread_entry, handle) != 0) {
        free(handle);
        return NULL;
    }
    return handle;
}

long long saq_std_thread_join(void *raw) {
    if (raw == NULL) {
        return 0;
    }
    SaqThreadHandle *handle = (SaqThreadHandle *)raw;
    pthread_join(handle->thread, NULL);
    long long result = handle->result;
    free(handle);
    return result;
}

#if defined(__APPLE__)
void saq_sandbox_apply(const char *profile, unsigned long long length) {
    char *text = (char *)malloc((size_t)length + 1);
    if (text == NULL) {
        return;
    }
    memcpy(text, profile, (size_t)length);
    text[length] = '\0';
    char *error = NULL;
    if (sandbox_init(text, 0, &error) != 0) {
        fputs("saq sandbox: ", stderr);
        if (error != NULL) {
            fputs(error, stderr);
            sandbox_free_error(error);
        }
        fputc('\n', stderr);
        free(text);
        _exit(126);
    }
    free(text);
}

long long saq_std_sandbox_run(
    const char *profile,
    unsigned long long length,
    void *task
) {
    if (task == NULL) {
        return -1;
    }
    char *text = saq_path_copy(profile, length);
    if (text == NULL) {
        return -1;
    }
    fflush(NULL);
    pid_t pid = fork();
    if (pid < 0) {
        free(text);
        return -1;
    }
    if (pid == 0) {
        char *error = NULL;
        if (sandbox_init(text, 0, &error) != 0) {
            if (error != NULL) {
                fputs(error, stderr);
                sandbox_free_error(error);
            }
            _exit(125);
        }
        long long result = ((long long (*)(void))task)();
        fflush(NULL);
        _exit((int)(result & 0xff));
    }
    free(text);
    int status = 0;
    if (waitpid(pid, &status, 0) < 0) {
        return -1;
    }
    if (WIFEXITED(status)) {
        return WEXITSTATUS(status);
    }
    return -1;
}
#else
void saq_sandbox_apply(const char *profile, unsigned long long length) {
    (void)profile;
    (void)length;
}

long long saq_std_sandbox_run(
    const char *profile,
    unsigned long long length,
    void *task
) {
    (void)profile;
    (void)length;
    (void)task;
    return -1;
}
#endif

void *saq_std_mutex_new(void) {
    pthread_mutex_t *mutex = (pthread_mutex_t *)calloc(1, sizeof(pthread_mutex_t));
    if (mutex == NULL) {
        return NULL;
    }
    if (pthread_mutex_init(mutex, NULL) != 0) {
        free(mutex);
        return NULL;
    }
    return mutex;
}

void saq_std_mutex_lock(void *raw) {
    if (raw != NULL) {
        pthread_mutex_lock((pthread_mutex_t *)raw);
    }
}

void saq_std_mutex_unlock(void *raw) {
    if (raw != NULL) {
        pthread_mutex_unlock((pthread_mutex_t *)raw);
    }
}

long long saq_std_time_now(void) {
    return (long long)time(NULL);
}

void saq_std_sleep_ms(long long ms) {
    if (ms < 0) {
        ms = 0;
    }
    usleep((useconds_t)(ms * 1000));
}

unsigned long long saq_std_random_u64(void) {
    return ((unsigned long long)rand() << 32) ^ (unsigned long long)rand();
}

void *saq_std_ptr_offset(void *ptr, long long offset) {
    if (ptr == NULL) {
        return NULL;
    }
    return (void *)((unsigned char *)ptr + offset);
}

int saq_ptr_is_null(void *ptr) {
    return ptr == NULL;
}

long long saq_thread_id(void) {
    return (long long)(uintptr_t)pthread_self();
}

long long saq_thread_handle_id(void *raw) {
    if (raw == NULL) {
        return 0;
    }
    SaqThreadHandle *handle = (SaqThreadHandle *)raw;
    return handle->id;
}

long long saq_call_i64(long long (*fn_ptr)(long long), long long value) {
    if (fn_ptr == NULL) {
        return 0;
    }
    return fn_ptr(value);
}

SaqString saq_call_string(SaqString (*fn_ptr)(SaqString), SaqString arg) {
    SaqString result = { NULL, 0 };
    if (fn_ptr == NULL) {
        return result;
    }
    return fn_ptr(arg);
}

void saq_thread_yield(void) {
    sched_yield();
}

static int saq_saved_argc = 0;
static char **saq_saved_argv = NULL;

char *saq_process_args(unsigned long long *out_len) {
#if defined(__APPLE__)
    int argc = *_NSGetArgc();
    char **argv = *_NSGetArgv();
#else
    int argc = 0;
    char **argv = NULL;
#endif
    saq_saved_argc = argc;
    saq_saved_argv = argv;
    size_t total = 1;
    for (int i = 0; i < argc; i++) {
        total += strlen(argv[i]) + 1;
    }
    char *result = (char *)saq_alloc(total);
    size_t used = 0;
    for (int i = 0; i < argc; i++) {
        size_t len = strlen(argv[i]);
        memcpy(result + used, argv[i], len);
        used += len;
        result[used++] = '\n';
    }
    result[used] = '\0';
    if (out_len != NULL) *out_len = used;
    return result;
}

long long saq_arg_count(void) {
#if defined(__APPLE__)
    return (long long)*_NSGetArgc();
#else
    return (long long)saq_saved_argc;
#endif
}

char *saq_arg_at(long long index, unsigned long long *out_len) {
#if defined(__APPLE__)
    int argc = *_NSGetArgc();
    char **argv = *_NSGetArgv();
#else
    int argc = saq_saved_argc;
    char **argv = saq_saved_argv;
#endif
    if (index < 0 || index >= argc || argv == NULL) {
        char *empty = (char *)saq_alloc(1);
        empty[0] = '\0';
        if (out_len != NULL) *out_len = 0;
        return empty;
    }
    const char *value = argv[index];
    unsigned long long len = strlen(value);
    if (out_len != NULL) *out_len = len;
    char *result = (char *)saq_alloc(len + 1);
    memcpy(result, value, (size_t)len + 1);
    return result;
}

char *saq_compress(const char *input, unsigned long long input_len, unsigned long long *out_len) {
    uLong bound = compressBound((uLong)input_len);
    char *result = (char *)saq_alloc(bound);
    uLongf dest_len = bound;
    int rc = compress2((Bytef *)result, &dest_len, (const Bytef *)input, (uLong)input_len, Z_DEFAULT_COMPRESSION);
    if (rc != Z_OK) {
        free(result);
        char *empty = (char *)saq_alloc(1);
        empty[0] = '\0';
        if (out_len != NULL) *out_len = 0;
        return empty;
    }
    if (out_len != NULL) *out_len = (unsigned long long)dest_len;
    return result;
}

char *saq_decompress(const char *input, unsigned long long input_len, unsigned long long *out_len) {
    unsigned long long capacity = input_len * 10 + 1024;
    if (capacity < 1024) capacity = 1024;
    char *result = (char *)saq_alloc(capacity);
    uLongf dest_len = (uLongf)capacity;
    int rc = uncompress((Bytef *)result, &dest_len, (const Bytef *)input, (uLong)input_len);
    if (rc != Z_OK) {
        free(result);
        char *empty = (char *)saq_alloc(1);
        empty[0] = '\0';
        if (out_len != NULL) *out_len = 0;
        return empty;
    }
    if (out_len != NULL) *out_len = (unsigned long long)dest_len;
    return result;
}

char *saq_sha256(const char *input, unsigned long long input_len, unsigned long long *out_len) {
    unsigned char digest[CC_SHA256_DIGEST_LENGTH];
    CC_SHA256(input, (CC_LONG)input_len, digest);
    static const char hex[] = "0123456789abcdef";
    unsigned long long out_size = CC_SHA256_DIGEST_LENGTH * 2;
    char *result = (char *)saq_alloc(out_size + 1);
    for (int i = 0; i < CC_SHA256_DIGEST_LENGTH; i++) {
        result[i * 2] = hex[digest[i] >> 4];
        result[i * 2 + 1] = hex[digest[i] & 15];
    }
    result[out_size] = '\0';
    if (out_len != NULL) *out_len = out_size;
    return result;
}

char *saq_sha512(const char *input, unsigned long long input_len, unsigned long long *out_len) {
    unsigned char digest[CC_SHA512_DIGEST_LENGTH];
    CC_SHA512(input, (CC_LONG)input_len, digest);
    static const char hex[] = "0123456789abcdef";
    unsigned long long out_size = CC_SHA512_DIGEST_LENGTH * 2;
    char *result = (char *)saq_alloc(out_size + 1);
    for (int i = 0; i < CC_SHA512_DIGEST_LENGTH; i++) {
        result[i * 2] = hex[digest[i] >> 4];
        result[i * 2 + 1] = hex[digest[i] & 15];
    }
    result[out_size] = '\0';
    if (out_len != NULL) *out_len = out_size;
    return result;
}

char *saq_hmac_sha256(const char *key, unsigned long long key_len, const char *data, unsigned long long data_len, unsigned long long *out_len) {
    unsigned char mac[CC_SHA256_DIGEST_LENGTH];
    CCHmac(kCCHmacAlgSHA256, key, (size_t)key_len, data, (size_t)data_len, mac);
    static const char hex[] = "0123456789abcdef";
    unsigned long long out_size = CC_SHA256_DIGEST_LENGTH * 2;
    char *result = (char *)saq_alloc(out_size + 1);
    for (int i = 0; i < CC_SHA256_DIGEST_LENGTH; i++) {
        result[i * 2] = hex[mac[i] >> 4];
        result[i * 2 + 1] = hex[mac[i] & 15];
    }
    result[out_size] = '\0';
    if (out_len != NULL) *out_len = out_size;
    return result;
}

char *saq_str_line(const char *text, unsigned long long len, unsigned long long *out_len, long long index) {
    unsigned long long start = 0;
    unsigned long long line_no = 0;
    while (line_no < (unsigned long long)index && start < len) {
        if (text[start] == '\n') {
            line_no++;
        }
        start++;
    }
    unsigned long long end = start;
    while (end < len && text[end] != '\n') {
        end++;
    }
    unsigned long long line_len = end - start;
    if (out_len != NULL) *out_len = line_len;
    char *result = (char *)saq_alloc(line_len + 1);
    memcpy(result, text + start, (size_t)line_len);
    result[line_len] = '\0';
    return result;
}

unsigned long long saq_str_hash(const char *text, unsigned long long len) {
    unsigned long long h = 0;
    for (unsigned long long i = 0; i < len; i++) {
        h = h * 31 + (unsigned char)text[i];
    }
    return h;
}

unsigned long long saq_hash_bytes(const char *text, unsigned long long len) {
    unsigned long long h = 5381;
    for (unsigned long long i = 0; i < len; i++) {
        h = ((h << 5) + h) + (unsigned char)text[i];
    }
    return h;
}

long long saq_str_find_byte(const char *text, unsigned long long len, long long byte) {
    for (unsigned long long i = 0; i < len; i++) {
        if ((unsigned char)text[i] == (unsigned char)byte) {
            return (long long)i;
        }
    }
    return -1;
}

typedef struct {
    void *data;
    unsigned long long len;
    unsigned long long cap;
} SaqVector;

void saq_buffer_append(SaqVector *v, const char *data, unsigned long long len) {
    if (v == NULL || data == NULL || len == 0) {
        return;
    }
    if (v->len + len > v->cap) {
        unsigned long long new_cap = v->cap == 0 ? len : v->cap;
        while (new_cap < v->len + len) {
            new_cap *= 2;
        }
        void *new_data = realloc(v->data, (size_t)new_cap);
        if (new_data == NULL) {
            return;
        }
        v->data = new_data;
        v->cap = new_cap;
    }
    memcpy((unsigned char *)v->data + v->len, data, (size_t)len);
    v->len += len;
}

static int saq_http_parse_url(const char *url, unsigned long long url_len, char *host, size_t host_size, int *port, char *path, size_t path_size) {
    char *copy = saq_path_copy(url, url_len);
    if (copy == NULL) return 0;
    char *p = copy;
    if (strncmp(p, "http://", 7) == 0) p += 7;
    else if (strncmp(p, "https://", 8) == 0) p += 8;
    char *slash = strchr(p, '/');
    char *colon = strchr(p, ':');
    if (colon != NULL && (slash == NULL || colon < slash)) {
        size_t host_len = (size_t)(colon - p);
        if (host_len >= host_size) host_len = host_size - 1;
        memcpy(host, p, host_len);
        host[host_len] = '\0';
        *port = atoi(colon + 1);
    } else {
        size_t host_len = slash != NULL ? (size_t)(slash - p) : strlen(p);
        if (host_len >= host_size) host_len = host_size - 1;
        memcpy(host, p, host_len);
        host[host_len] = '\0';
        *port = 80;
    }
    if (slash != NULL) {
        snprintf(path, path_size, "%s", slash);
    } else {
        strcpy(path, "/");
    }
    free(copy);
    if (*port <= 0) *port = 80;
    return 1;
}

char *saq_http_request(const char *method, const char *url, unsigned long long url_len, const char *body, unsigned long long body_len, unsigned long long *out_len) {
    char host[256];
    char path[2048];
    int port = 80;
    host[0] = '\0';
    path[0] = '\0';
    if (!saq_http_parse_url(url, url_len, host, sizeof(host), &port, path, sizeof(path))) {
        char *empty = (char *)saq_alloc(1);
        empty[0] = '\0';
        if (out_len != NULL) *out_len = 0;
        return empty;
    }
    int sock = socket(AF_INET, SOCK_STREAM, 0);
    if (sock < 0) {
        char *empty = (char *)saq_alloc(1);
        empty[0] = '\0';
        if (out_len != NULL) *out_len = 0;
        return empty;
    }
    struct sockaddr_in addr;
    memset(&addr, 0, sizeof(addr));
    addr.sin_family = AF_INET;
    addr.sin_port = htons((unsigned short)port);
    struct hostent *he = gethostbyname(host);
    if (he == NULL) {
        close(sock);
        char *empty = (char *)saq_alloc(1);
        empty[0] = '\0';
        if (out_len != NULL) *out_len = 0;
        return empty;
    }
    memcpy(&addr.sin_addr, he->h_addr_list[0], (size_t)he->h_length);
    if (connect(sock, (struct sockaddr *)&addr, sizeof(addr)) != 0) {
        close(sock);
        char *empty = (char *)saq_alloc(1);
        empty[0] = '\0';
        if (out_len != NULL) *out_len = 0;
        return empty;
    }
    char header[4096];
    int header_len = snprintf(header, sizeof(header),
        "%s %s HTTP/1.1\r\nHost: %s\r\nConnection: close\r\nContent-Length: %llu\r\n\r\n",
        method, path, host, (unsigned long long)body_len);
    if (header_len < 0) header_len = 0;
    send(sock, header, (size_t)header_len, 0);
    if (body_len > 0 && body != NULL) {
        send(sock, body, (size_t)body_len, 0);
    }
    size_t capacity = 4096;
    size_t used = 0;
    char *response = (char *)saq_alloc(capacity);
    response[0] = '\0';
    char chunk[4096];
    ssize_t received;
    while ((received = recv(sock, chunk, sizeof(chunk), 0)) > 0) {
        if (used + (size_t)received + 1 > capacity) {
            capacity *= 2;
            char *new_response = (char *)saq_alloc(capacity);
            memcpy(new_response, response, used);
            free(response);
            response = new_response;
        }
        memcpy(response + used, chunk, (size_t)received);
        used += (size_t)received;
        response[used] = '\0';
    }
    close(sock);
    // extract body after blank line
    char *body_start = NULL;
    for (size_t i = 0; i + 3 < used; i++) {
        if (response[i] == '\r' && response[i+1] == '\n' && response[i+2] == '\r' && response[i+3] == '\n') {
            body_start = response + i + 4;
            break;
        }
    }
    if (body_start == NULL) {
        body_start = response;
    }
    size_t body_size = used - (size_t)(body_start - response);
    char *result = (char *)saq_alloc(body_size + 1);
    memcpy(result, body_start, body_size);
    result[body_size] = '\0';
    free(response);
    if (out_len != NULL) *out_len = body_size;
    return result;
}

char *saq_http_get(const char *url, unsigned long long url_len, unsigned long long *out_len) {
    return saq_http_request("GET", url, url_len, NULL, 0, out_len);
}

char *saq_http_post(const char *url, unsigned long long url_len, const char *body, unsigned long long body_len, unsigned long long *out_len) {
    return saq_http_request("POST", url, url_len, body, body_len, out_len);
}

void saq_http_serve(long long port, void *handler_ptr) {
    typedef SaqString (*SaqHandler)(SaqString);
    SaqHandler handler = (SaqHandler)handler_ptr;
    int server = socket(AF_INET, SOCK_STREAM, 0);
    if (server < 0) return;
    int opt = 1;
    setsockopt(server, SOL_SOCKET, SO_REUSEADDR, &opt, sizeof(opt));
    struct sockaddr_in addr;
    memset(&addr, 0, sizeof(addr));
    addr.sin_family = AF_INET;
    addr.sin_addr.s_addr = htonl(INADDR_ANY);
    addr.sin_port = htons((unsigned short)port);
    if (bind(server, (struct sockaddr *)&addr, sizeof(addr)) != 0) {
        close(server);
        return;
    }
    if (listen(server, 16) != 0) {
        close(server);
        return;
    }
    for (;;) {
        int client = accept(server, NULL, NULL);
        if (client < 0) continue;
        size_t capacity = 8192;
        char *buffer = (char *)saq_alloc(capacity);
        size_t used = 0;
        ssize_t received;
        while (used + 1 < capacity && (received = recv(client, buffer + used, capacity - used - 1, 0)) > 0) {
            used += (size_t)received;
            buffer[used] = '\0';
            if (strstr(buffer, "\r\n\r\n") != NULL) {
                break;
            }
        }
        buffer[used] = '\0';
        SaqString request = { buffer, (long long)used };
        SaqString response = handler != NULL ? handler(request) : (SaqString){ NULL, 0 };
        char header[256];
        int header_len = snprintf(header, sizeof(header),
            "HTTP/1.1 200 OK\r\nContent-Length: %lld\r\nConnection: close\r\n\r\n",
            response.len);
        if (header_len < 0) header_len = 0;
        send(client, header, (size_t)header_len, 0);
        if (response.len > 0 && response.ptr != NULL) {
            send(client, response.ptr, (size_t)response.len, 0);
            free(response.ptr);
        }
        close(client);
    }
}

void *saq_dlopen(const char *path, unsigned long long path_len) {
    char *copy = saq_path_copy(path, path_len);
    void *handle = dlopen(copy, RTLD_NOW);
    free(copy);
    return handle;
}

void *saq_dlsym(void *handle, const char *symbol, unsigned long long symbol_len) {
    char *copy = saq_path_copy(symbol, symbol_len);
    void *result = dlsym(handle, copy);
    free(copy);
    return result;
}

long long saq_dlclose(void *handle) {
    return dlclose(handle) == 0 ? 1 : 0;
}

char *saq_dlerror(unsigned long long *out_len) {
    const char *error = dlerror();
    if (error == NULL) error = "";
    unsigned long long len = strlen(error);
    if (out_len != NULL) *out_len = len;
    char *result = (char *)saq_alloc(len + 1);
    memcpy(result, error, (size_t)len + 1);
    return result;
}

int saq_ip_is_ipv4(const char *text, unsigned long long len) {
    char *copy = saq_path_copy(text, len);
    struct in_addr addr;
    int ok = inet_pton(AF_INET, copy, &addr) == 1;
    free(copy);
    return ok;
}

int saq_ip_is_ipv6(const char *text, unsigned long long len) {
    char *copy = saq_path_copy(text, len);
    struct in6_addr addr;
    int ok = inet_pton(AF_INET6, copy, &addr) == 1;
    free(copy);
    return ok;
}

int saq_ip_is_loopback(const char *text, unsigned long long len) {
    char *copy = saq_path_copy(text, len);
    struct in_addr addr4;
    if (inet_pton(AF_INET, copy, &addr4) == 1) {
        free(copy);
        return (ntohl(addr4.s_addr) & 0xff000000u) == 0x7f000000u;
    }
    struct in6_addr addr6;
    if (inet_pton(AF_INET6, copy, &addr6) == 1) {
        free(copy);
        return IN6_IS_ADDR_LOOPBACK(&addr6);
    }
    free(copy);
    return 0;
}

int saq_ip_is_private(const char *text, unsigned long long len) {
    char *copy = saq_path_copy(text, len);
    struct in_addr addr;
    if (inet_pton(AF_INET, copy, &addr) == 1) {
        unsigned int ip = ntohl(addr.s_addr);
        free(copy);
        if ((ip & 0xff000000u) == 0x0a000000u) return 1;
        if ((ip & 0xfff00000u) == 0xac100000u) return 1;
        if ((ip & 0xffff0000u) == 0xc0a80000u) return 1;
        return 0;
    }
    free(copy);
    return 0;
}

int saq_ip_is_multicast(const char *text, unsigned long long len) {
    char *copy = saq_path_copy(text, len);
    struct in_addr addr;
    if (inet_pton(AF_INET, copy, &addr) == 1) {
        unsigned int ip = ntohl(addr.s_addr);
        free(copy);
        return (ip & 0xf0000000u) == 0xe0000000u;
    }
    struct in6_addr addr6;
    if (inet_pton(AF_INET6, copy, &addr6) == 1) {
        free(copy);
        return (addr6.s6_addr[0] & 0xff) == 0xff;
    }
    free(copy);
    return 0;
}

char *saq_dns_resolve(const char *host, unsigned long long host_len, unsigned long long *out_len) {
    char *copy = saq_path_copy(host, host_len);
    struct hostent *he = gethostbyname(copy);
    free(copy);
    if (he == NULL || he->h_addr_list == NULL || he->h_addr_list[0] == NULL) {
        char *empty = (char *)saq_alloc(1);
        empty[0] = '\0';
        if (out_len != NULL) *out_len = 0;
        return empty;
    }
    char buffer[INET6_ADDRSTRLEN];
    if (he->h_addrtype == AF_INET) {
        inet_ntop(AF_INET, he->h_addr_list[0], buffer, sizeof(buffer));
    } else {
        inet_ntop(AF_INET6, he->h_addr_list[0], buffer, sizeof(buffer));
    }
    unsigned long long len = strlen(buffer);
    if (out_len != NULL) *out_len = len;
    char *result = (char *)saq_alloc(len + 1);
    memcpy(result, buffer, (size_t)len + 1);
    return result;
}

char *saq_str_to_upper(const char *input, unsigned long long input_len, unsigned long long *out_len) {
    char *result = (char *)saq_alloc(input_len + 1);
    for (unsigned long long i = 0; i < input_len; i++) {
        unsigned char c = (unsigned char)input[i];
        if (c >= 'a' && c <= 'z') c = (unsigned char)(c - 'a' + 'A');
        result[i] = (char)c;
    }
    result[input_len] = '\0';
    if (out_len != NULL) *out_len = input_len;
    return result;
}

char *saq_str_to_lower(const char *input, unsigned long long input_len, unsigned long long *out_len) {
    char *result = (char *)saq_alloc(input_len + 1);
    for (unsigned long long i = 0; i < input_len; i++) {
        unsigned char c = (unsigned char)input[i];
        if (c >= 'A' && c <= 'Z') c = (unsigned char)(c - 'A' + 'a');
        result[i] = (char)c;
    }
    result[input_len] = '\0';
    if (out_len != NULL) *out_len = input_len;
    return result;
}

char *saq_str_trim(const char *input, unsigned long long input_len, unsigned long long *out_len) {
    unsigned long long start = 0;
    unsigned long long end = input_len;
    while (start < end && (input[start] == ' ' || input[start] == '\\t' || input[start] == '\n' || input[start] == '\\r')) start++;
    while (end > start && (input[end-1] == ' ' || input[end-1] == '\\t' || input[end-1] == '\n' || input[end-1] == '\\r')) end--;
    unsigned long long len = end - start;
    char *result = (char *)saq_alloc(len + 1);
    memcpy(result, input + start, (size_t)len);
    result[len] = '\0';
    if (out_len != NULL) *out_len = len;
    return result;
}

char *saq_str_substring(const char *input, unsigned long long input_len, long long start, long long length, unsigned long long *out_len) {
    if (start < 0) start = 0;
    if (start > (long long)input_len) start = (long long)input_len;
    if (length < 0) length = 0;
    if ((unsigned long long)(start + length) > input_len) {
        length = (long long)input_len - start;
    }
    if (length < 0) length = 0;
    unsigned long long len = (unsigned long long)length;
    char *result = (char *)saq_alloc(len + 1);
    memcpy(result, input + start, (size_t)len);
    result[len] = '\0';
    if (out_len != NULL) *out_len = len;
    return result;
}

char *saq_str_replace(const char *input, unsigned long long input_len, const char *from, unsigned long long from_len, const char *to, unsigned long long to_len, unsigned long long *out_len) {
    if (from_len == 0) {
        unsigned long long len = input_len;
        char *result = (char *)saq_alloc(len + 1);
        memcpy(result, input, (size_t)len);
        result[len] = '\0';
        if (out_len != NULL) *out_len = len;
        return result;
    }
    size_t capacity = input_len + 1;
    char *result = (char *)saq_alloc(capacity);
    unsigned long long used = 0;
    unsigned long long i = 0;
    while (i < input_len) {
        if (i + from_len <= input_len && memcmp(input + i, from, (size_t)from_len) == 0) {
            if (used + to_len + 1 > capacity) {
                capacity = (used + to_len + 1) * 2;
                char *new_result = (char *)saq_alloc(capacity);
                memcpy(new_result, result, (size_t)used);
                free(result);
                result = new_result;
            }
            memcpy(result + used, to, (size_t)to_len);
            used += to_len;
            i += from_len;
        } else {
            if (used + 2 > capacity) {
                capacity *= 2;
                char *new_result = (char *)saq_alloc(capacity);
                memcpy(new_result, result, (size_t)used);
                free(result);
                result = new_result;
            }
            result[used++] = input[i++];
        }
    }
    result[used] = '\0';
    if (out_len != NULL) *out_len = used;
    return result;
}

void saq_str_copy_to(void *dst, const char *src, unsigned long long len) {
    if (dst == NULL || src == NULL) return;
    memcpy(dst, src, (size_t)len);
}

char *saq_str_concat(const char *a, unsigned long long a_len, const char *b, unsigned long long b_len, unsigned long long *out_len) {
    unsigned long long total = a_len + b_len;
    char *result = (char *)saq_alloc(total + 1);
    memcpy(result, a, (size_t)a_len);
    memcpy(result + a_len, b, (size_t)b_len);
    result[total] = '\0';
    if (out_len != NULL) *out_len = total;
    return result;
}

char *saq_uname_info(unsigned long long *out_len) {
    struct utsname info;
    if (uname(&info) != 0) {
        info.sysname[0] = '\0';
        info.nodename[0] = '\0';
        info.release[0] = '\0';
        info.version[0] = '\0';
        info.machine[0] = '\0';
    }
    size_t total = strlen(info.sysname) + strlen(info.nodename) + strlen(info.release) +
                   strlen(info.version) + strlen(info.machine) + 5;
    char *result = (char *)saq_alloc(total);
    snprintf(result, total, "%s\n%s\n%s\n%s\n%s",
             info.sysname, info.nodename, info.release, info.version, info.machine);
    if (out_len != NULL) *out_len = strlen(result);
    return result;
}

char *saq_net_interfaces(unsigned long long *out_len) {
    struct ifaddrs *ifaddr = NULL;
    if (getifaddrs(&ifaddr) != 0) {
        char *empty = (char *)saq_alloc(1);
        empty[0] = '\0';
        if (out_len != NULL) *out_len = 0;
        return empty;
    }
    size_t capacity = 1024;
    size_t used = 0;
    char *buffer = (char *)saq_alloc(capacity);
    buffer[0] = '\0';
    struct ifaddrs *ifa;
    for (ifa = ifaddr; ifa != NULL; ifa = ifa->ifa_next) {
        if (ifa->ifa_name == NULL) continue;
        // only list each unique name once
        char *existing = strstr(buffer, ifa->ifa_name);
        if (existing != NULL && (existing == buffer || existing[-1] == '\n') &&
            existing[strlen(ifa->ifa_name)] == '\n') {
            continue;
        }
        size_t name_len = strlen(ifa->ifa_name);
        if (used + name_len + 2 > capacity) {
            capacity *= 2;
            char *new_buffer = (char *)saq_alloc(capacity);
            memcpy(new_buffer, buffer, used);
            free(buffer);
            buffer = new_buffer;
        }
        memcpy(buffer + used, ifa->ifa_name, name_len);
        used += name_len;
        buffer[used++] = '\n';
        buffer[used] = '\0';
    }
    freeifaddrs(ifaddr);
    if (out_len != NULL) *out_len = used;
    return buffer;
}

char *saq_net_interface_addresses(const char *name, unsigned long long name_len, unsigned long long *out_len) {
    char *copy = saq_path_copy(name, name_len);
    struct ifaddrs *ifaddr = NULL;
    if (getifaddrs(&ifaddr) != 0) {
        free(copy);
        char *empty = (char *)saq_alloc(1);
        empty[0] = '\0';
        if (out_len != NULL) *out_len = 0;
        return empty;
    }
    size_t capacity = 1024;
    size_t used = 0;
    char *buffer = (char *)saq_alloc(capacity);
    buffer[0] = '\0';
    struct ifaddrs *ifa;
    for (ifa = ifaddr; ifa != NULL; ifa = ifa->ifa_next) {
        if (ifa->ifa_name == NULL || strcmp(ifa->ifa_name, copy) != 0 || ifa->ifa_addr == NULL) continue;
        char addr[128];
        addr[0] = '\0';
        if (ifa->ifa_addr->sa_family == AF_INET) {
            inet_ntop(AF_INET, &((struct sockaddr_in *)ifa->ifa_addr)->sin_addr, addr, sizeof(addr));
        } else if (ifa->ifa_addr->sa_family == AF_INET6) {
            inet_ntop(AF_INET6, &((struct sockaddr_in6 *)ifa->ifa_addr)->sin6_addr, addr, sizeof(addr));
        }
        if (addr[0] == '\0') continue;
        size_t addr_len = strlen(addr);
        if (used + addr_len + 2 > capacity) {
            capacity *= 2;
            char *new_buffer = (char *)saq_alloc(capacity);
            memcpy(new_buffer, buffer, used);
            free(buffer);
            buffer = new_buffer;
        }
        memcpy(buffer + used, addr, addr_len);
        used += addr_len;
        buffer[used++] = '\n';
        buffer[used] = '\0';
    }
    free(copy);
    freeifaddrs(ifaddr);
    if (out_len != NULL) *out_len = used;
    return buffer;
}

int saq_net_interface_is_up(const char *name, unsigned long long name_len) {
    char *copy = saq_path_copy(name, name_len);
    struct ifaddrs *ifaddr = NULL;
    int result = 0;
    if (getifaddrs(&ifaddr) == 0) {
        struct ifaddrs *ifa;
        for (ifa = ifaddr; ifa != NULL; ifa = ifa->ifa_next) {
            if (ifa->ifa_name != NULL && strcmp(ifa->ifa_name, copy) == 0) {
                if (ifa->ifa_flags & IFF_UP) result = 1;
                break;
            }
        }
        freeifaddrs(ifaddr);
    }
    free(copy);
    return result;
}

char *saq_net_interface_mac(const char *name, unsigned long long name_len, unsigned long long *out_len) {
    char *empty = (char *)saq_alloc(1);
    empty[0] = '\0';
    if (out_len != NULL) *out_len = 0;
    return empty;
}

char *saq_thread_name(unsigned long long *out_len) {
    char buffer[256];
    buffer[0] = '\0';
    pthread_getname_np(pthread_self(), buffer, sizeof(buffer));
    unsigned long long len = strlen(buffer);
    if (out_len != NULL) *out_len = len;
    char *result = (char *)saq_alloc(len + 1);
    memcpy(result, buffer, (size_t)len + 1);
    return result;
}

void saq_thread_set_name(const char *name, unsigned long long name_len) {
    char *copy = saq_path_copy(name, name_len);
    if (copy != NULL) {
        pthread_setname_np(copy);
        free(copy);
    }
}

void saq_mem_copy(void *dst, const void *src, long long size) {
    if (dst == NULL || src == NULL || size <= 0) {
        return;
    }
    memcpy(dst, src, (size_t)size);
}

void saq_mem_set(void *dst, long long value, long long size) {
    if (dst == NULL || size <= 0) {
        return;
    }
    memset(dst, (int)value, (size_t)size);
}

void saq_mem_zero(void *dst, long long size) {
    if (dst == NULL || size <= 0) {
        return;
    }
    memset(dst, 0, (size_t)size);
}

long long saq_mem_compare(const void *a, const void *b, long long size) {
    if (a == NULL || b == NULL) {
        return 0;
    }
    if (size <= 0) {
        return 0;
    }
    return (long long)memcmp(a, b, (size_t)size);
}

long long saq_parse_i64(const char *text, unsigned long long length) {
    char *copy = saq_path_copy(text, length);
    if (copy == NULL) {
        return 0;
    }
    char *end = NULL;
    long long value = strtoll(copy, &end, 10);
    free(copy);
    return value;
}

double saq_parse_f64(const char *text, unsigned long long length) {
    char *copy = saq_path_copy(text, length);
    if (copy == NULL) {
        return 0.0;
    }
    char *end = NULL;
    double value = strtod(copy, &end);
    free(copy);
    return value;
}

char *saq_f64_to_string(double value, unsigned long long *out_len) {
    char buffer[64];
    int written = snprintf(buffer, sizeof(buffer), "%.17g", value);
    if (written < 0) written = 0;
    if (out_len != NULL) *out_len = (unsigned long long)written;
    char *result = (char *)saq_alloc((unsigned long long)written + 1);
    memcpy(result, buffer, (size_t)written + 1);
    return result;
}

char *saq_path_join(const char *a, unsigned long long a_len, const char *b, unsigned long long b_len, unsigned long long *out_len) {
    char *left = saq_path_copy(a, a_len);
    char *right = saq_path_copy(b, b_len);
    size_t total = strlen(left) + strlen(right) + 2;
    char *result = (char *)saq_alloc(total);
    if (right[0] == '/') {
        snprintf(result, total, "%s", right);
    } else if (left[strlen(left)-1] == '/') {
        snprintf(result, total, "%s%s", left, right);
    } else {
        snprintf(result, total, "%s/%s", left, right);
    }
    free(left);
    free(right);
    if (out_len != NULL) *out_len = strlen(result);
    return result;
}

char *saq_path_dirname(const char *path, unsigned long long path_len, unsigned long long *out_len) {
    char *copy = saq_path_copy(path, path_len);
    char *slash = strrchr(copy, '/');
    if (slash != NULL) {
        *slash = '\0';
        if (copy[0] == '\0') {
            strcpy(copy, "/");
        }
    } else {
        strcpy(copy, ".");
    }
    unsigned long long len = strlen(copy);
    if (out_len != NULL) *out_len = len;
    char *result = (char *)saq_alloc(len + 1);
    memcpy(result, copy, (size_t)len + 1);
    free(copy);
    return result;
}

char *saq_path_basename(const char *path, unsigned long long path_len, unsigned long long *out_len) {
    char *copy = saq_path_copy(path, path_len);
    char *slash = strrchr(copy, '/');
    char *base = slash != NULL ? slash + 1 : copy;
    unsigned long long len = strlen(base);
    if (out_len != NULL) *out_len = len;
    char *result = (char *)saq_alloc(len + 1);
    memcpy(result, base, (size_t)len + 1);
    free(copy);
    return result;
}

char *saq_path_extension(const char *path, unsigned long long path_len, unsigned long long *out_len) {
    char *copy = saq_path_copy(path, path_len);
    char *base = strrchr(copy, '/');
    base = base != NULL ? base + 1 : copy;
    char *dot = strrchr(base, '.');
    char *result;
    unsigned long long len = 0;
    if (dot != NULL && dot != base) {
        len = strlen(dot + 1);
        result = (char *)saq_alloc(len + 1);
        memcpy(result, dot + 1, (size_t)len + 1);
    } else {
        result = (char *)saq_alloc(1);
        result[0] = '\0';
    }
    if (out_len != NULL) *out_len = len;
    free(copy);
    return result;
}

int saq_dir_create(const char *path, unsigned long long path_len) {
    char *copy = saq_path_copy(path, path_len);
    int ok = mkdir(copy, 0777) == 0 || errno == EEXIST;
    free(copy);
    return ok;
}

int saq_dir_remove(const char *path, unsigned long long path_len) {
    char *copy = saq_path_copy(path, path_len);
    int ok = rmdir(copy) == 0;
    free(copy);
    return ok;
}

int saq_file_remove(const char *path, unsigned long long path_len) {
    char *copy = saq_path_copy(path, path_len);
    int ok = remove(copy) == 0;
    free(copy);
    return ok;
}

int saq_file_rename(const char *old_path, unsigned long long old_len, const char *new_path, unsigned long long new_len) {
    char *old_copy = saq_path_copy(old_path, old_len);
    char *new_copy = saq_path_copy(new_path, new_len);
    int ok = rename(old_copy, new_copy) == 0;
    free(old_copy);
    free(new_copy);
    return ok;
}

char *saq_dir_list(const char *path, unsigned long long path_len, unsigned long long *out_len) {
    char *copy = saq_path_copy(path, path_len);
    DIR *dir = opendir(copy);
    if (dir == NULL) {
        free(copy);
        char *empty = (char *)saq_alloc(1);
        empty[0] = '\0';
        if (out_len != NULL) *out_len = 0;
        return empty;
    }
    size_t capacity = 1024;
    size_t used = 0;
    char *buffer = (char *)saq_alloc(capacity);
    buffer[0] = '\0';
    struct dirent *entry;
    while ((entry = readdir(dir)) != NULL) {
        if (strcmp(entry->d_name, ".") == 0 || strcmp(entry->d_name, "..") == 0) {
            continue;
        }
        size_t name_len = strlen(entry->d_name);
        if (used + name_len + 2 > capacity) {
            capacity *= 2;
            char *new_buffer = (char *)saq_alloc(capacity);
            memcpy(new_buffer, buffer, used);
            free(buffer);
            buffer = new_buffer;
        }
        memcpy(buffer + used, entry->d_name, name_len);
        used += name_len;
        buffer[used++] = '\n';
        buffer[used] = '\0';
    }
    closedir(dir);
    free(copy);
    if (out_len != NULL) *out_len = used;
    return buffer;
}

int saq_is_dir(const char *path, unsigned long long path_len) {
    char *copy = saq_path_copy(path, path_len);
    struct stat st;
    int ok = stat(copy, &st) == 0 && S_ISDIR(st.st_mode);
    free(copy);
    return ok;
}

int saq_file_append(const char *path, unsigned long long path_len, const char *data, unsigned long long data_len) {
    char *copy = saq_path_copy(path, path_len);
    FILE *file = fopen(copy, "ab");
    free(copy);
    if (file == NULL) {
        return 0;
    }
    size_t written = fwrite(data, 1, (size_t)data_len, file);
    int ok = fclose(file) == 0 && written == (size_t)data_len;
    return ok;
}

char *saq_i64_to_string(long long value, unsigned long long *out_len) {
    char buffer[64];
    int written = snprintf(buffer, sizeof(buffer), "%lld", (long long)value);
    if (written < 0) {
        written = 0;
    }
    if (out_len != NULL) {
        *out_len = (unsigned long long)written;
    }
    char *result = (char *)saq_alloc((unsigned long long)written + 1);
    memcpy(result, buffer, (size_t)written + 1);
    return result;
}

static const char saq_base64_table[] = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

char *saq_base64_encode(const char *input, unsigned long long input_len, unsigned long long *out_len) {
    unsigned long long out_size = ((input_len + 2) / 3) * 4;
    char *result = (char *)saq_alloc(out_size + 1);
    unsigned long long i = 0, j = 0;
    while (i < input_len) {
        unsigned int octet_a = (unsigned char)input[i++];
        unsigned int octet_b = i < input_len ? (unsigned char)input[i++] : 0;
        unsigned int octet_c = i < input_len ? (unsigned char)input[i++] : 0;
        unsigned int triple = (octet_a << 16) | (octet_b << 8) | octet_c;
        result[j++] = saq_base64_table[(triple >> 18) & 63];
        result[j++] = saq_base64_table[(triple >> 12) & 63];
        result[j++] = i > input_len + 1 ? '=' : saq_base64_table[(triple >> 6) & 63];
        result[j++] = i > input_len ? '=' : saq_base64_table[triple & 63];
    }
    result[out_size] = '\0';
    if (out_len != NULL) *out_len = out_size;
    return result;
}

static int saq_base64_value(char ch) {
    if (ch >= 'A' && ch <= 'Z') return ch - 'A';
    if (ch >= 'a' && ch <= 'z') return ch - 'a' + 26;
    if (ch >= '0' && ch <= '9') return ch - '0' + 52;
    if (ch == '+') return 62;
    if (ch == '/') return 63;
    return -1;
}

char *saq_base64_decode(const char *input, unsigned long long input_len, unsigned long long *out_len) {
    unsigned long long capacity = input_len;
    char *result = (char *)saq_alloc(capacity + 1);
    unsigned long long i = 0, j = 0;
    while (i < input_len) {
        while (i < input_len && (input[i] == '\n' || input[i] == '\r' || input[i] == ' ')) i++;
        if (i >= input_len) break;
        int v0 = saq_base64_value(input[i++]);
        while (i < input_len && (input[i] == '\n' || input[i] == '\r' || input[i] == ' ')) i++;
        int v1 = i < input_len ? saq_base64_value(input[i++]) : -1;
        while (i < input_len && (input[i] == '\n' || input[i] == '\r' || input[i] == ' ')) i++;
        int v2 = i < input_len ? saq_base64_value(input[i]) : -1;
        if (input[i] == '=') { v2 = -2; i++; } else if (v2 >= 0) { i++; }
        while (i < input_len && (input[i] == '\n' || input[i] == '\r' || input[i] == ' ')) i++;
        int v3 = i < input_len ? saq_base64_value(input[i]) : -1;
        if (i < input_len && input[i] == '=') { v3 = -2; i++; } else if (v3 >= 0) { i++; }
        if (v0 < 0 || v1 < 0) break;
        unsigned int triple = (v0 << 18) | (v1 << 12) | ((v2 >= 0 ? v2 : 0) << 6) | (v3 >= 0 ? v3 : 0);
        result[j++] = (char)((triple >> 16) & 255);
        if (v2 != -2) result[j++] = (char)((triple >> 8) & 255);
        if (v3 != -2) result[j++] = (char)(triple & 255);
        if (v2 == -2 || v3 == -2) break;
    }
    result[j] = '\0';
    if (out_len != NULL) *out_len = j;
    return result;
}

char *saq_hex_encode(const char *input, unsigned long long input_len, unsigned long long *out_len) {
    static const char hex[] = "0123456789abcdef";
    unsigned long long out_size = input_len * 2;
    char *result = (char *)saq_alloc(out_size + 1);
    for (unsigned long long i = 0; i < input_len; i++) {
        unsigned char byte = (unsigned char)input[i];
        result[i * 2] = hex[byte >> 4];
        result[i * 2 + 1] = hex[byte & 15];
    }
    result[out_size] = '\0';
    if (out_len != NULL) *out_len = out_size;
    return result;
}

char *saq_hex_decode(const char *input, unsigned long long input_len, unsigned long long *out_len) {
    if (input_len % 2 != 0) {
        char *empty = (char *)saq_alloc(1);
        empty[0] = '\0';
        if (out_len != NULL) *out_len = 0;
        return empty;
    }
    unsigned long long out_size = input_len / 2;
    char *result = (char *)saq_alloc(out_size + 1);
    for (unsigned long long i = 0; i < out_size; i++) {
        char high = input[i * 2];
        char low = input[i * 2 + 1];
        int hv = (high >= '0' && high <= '9') ? high - '0' :
                 (high >= 'a' && high <= 'f') ? high - 'a' + 10 :
                 (high >= 'A' && high <= 'F') ? high - 'A' + 10 : 0;
        int lv = (low >= '0' && low <= '9') ? low - '0' :
                 (low >= 'a' && low <= 'f') ? low - 'a' + 10 :
                 (low >= 'A' && low <= 'F') ? low - 'A' + 10 : 0;
        result[i] = (char)((hv << 4) | lv);
    }
    result[out_size] = '\0';
    if (out_len != NULL) *out_len = out_size;
    return result;
}

char *saq_url_encode(const char *input, unsigned long long input_len, unsigned long long *out_len) {
    unsigned long long capacity = input_len * 3 + 1;
    char *result = (char *)saq_alloc(capacity);
    unsigned long long j = 0;
    for (unsigned long long i = 0; i < input_len; i++) {
        unsigned char c = (unsigned char)input[i];
        if ((c >= 'a' && c <= 'z') || (c >= 'A' && c <= 'Z') || (c >= '0' && c <= '9') ||
            c == '-' || c == '_' || c == '.' || c == '~') {
            result[j++] = (char)c;
        } else {
            static const char hex[] = "0123456789ABCDEF";
            result[j++] = '%';
            result[j++] = hex[c >> 4];
            result[j++] = hex[c & 15];
        }
    }
    result[j] = '\0';
    if (out_len != NULL) *out_len = j;
    return result;
}

char *saq_url_decode(const char *input, unsigned long long input_len, unsigned long long *out_len) {
    char *result = (char *)saq_alloc(input_len + 1);
    unsigned long long j = 0;
    for (unsigned long long i = 0; i < input_len; i++) {
        if (input[i] == '%' && i + 2 < input_len) {
            int high = (input[i+1] >= '0' && input[i+1] <= '9') ? input[i+1]-'0' :
                      (input[i+1] >= 'a' && input[i+1] <= 'f') ? input[i+1]-'a'+10 :
                      (input[i+1] >= 'A' && input[i+1] <= 'F') ? input[i+1]-'A'+10 : -1;
            int low = (input[i+2] >= '0' && input[i+2] <= '9') ? input[i+2]-'0' :
                     (input[i+2] >= 'a' && input[i+2] <= 'f') ? input[i+2]-'a'+10 :
                     (input[i+2] >= 'A' && input[i+2] <= 'F') ? input[i+2]-'A'+10 : -1;
            if (high >= 0 && low >= 0) {
                result[j++] = (char)((high << 4) | low);
                i += 2;
            } else {
                result[j++] = input[i];
            }
        } else if (input[i] == '+') {
            result[j++] = ' ';
        } else {
            result[j++] = input[i];
        }
    }
    result[j] = '\0';
    if (out_len != NULL) *out_len = j;
    return result;
}

int saq_str_contains(const char *haystack, unsigned long long haystack_len,
                     const char *needle, unsigned long long needle_len) {
    if (needle_len == 0) {
        return 1;
    }
    if (needle_len > haystack_len) {
        return 0;
    }
    for (unsigned long long i = 0; i + needle_len <= haystack_len; i++) {
        if (memcmp(haystack + i, needle, (size_t)needle_len) == 0) {
            return 1;
        }
    }
    return 0;
}

int saq_str_starts_with(const char *value, unsigned long long value_len,
                        const char *prefix, unsigned long long prefix_len) {
    if (prefix_len > value_len) {
        return 0;
    }
    if (prefix_len == 0) {
        return 1;
    }
    return memcmp(value, prefix, (size_t)prefix_len) == 0;
}

int saq_str_ends_with(const char *value, unsigned long long value_len,
                      const char *suffix, unsigned long long suffix_len) {
    if (suffix_len > value_len) {
        return 0;
    }
    if (suffix_len == 0) {
        return 1;
    }
    return memcmp(value + (value_len - suffix_len), suffix, (size_t)suffix_len) == 0;
}

char *saq_std_env_get(const char *name, unsigned long long name_len, unsigned long long *out_len) {
    char *copy = saq_path_copy(name, name_len);
    if (copy == NULL) {
        if (out_len != NULL) *out_len = 0;
        return NULL;
    }
    const char *value = getenv(copy);
    free(copy);
    if (value == NULL) {
        if (out_len != NULL) *out_len = 0;
        char *empty = (char *)saq_alloc(1);
        empty[0] = '\0';
        return empty;
    }
    unsigned long long len = strlen(value);
    if (out_len != NULL) *out_len = len;
    char *result = (char *)saq_alloc(len + 1);
    memcpy(result, value, (size_t)len + 1);
    return result;
}

int saq_std_env_set(const char *name, unsigned long long name_len, const char *value, unsigned long long value_len) {
    char *n = saq_path_copy(name, name_len);
    char *v = saq_path_copy(value, value_len);
    if (n == NULL || v == NULL) {
        free(n);
        free(v);
        return 0;
    }
    int ok = setenv(n, v, 1) == 0;
    free(n);
    free(v);
    return ok;
}

char *saq_std_os_name(unsigned long long *out_len) {
#if defined(__APPLE__)
    const char *name = "macos";
#elif defined(_WIN32)
    const char *name = "windows";
#else
    const char *name = "linux";
#endif
    unsigned long long len = strlen(name);
    if (out_len != NULL) *out_len = len;
    char *result = (char *)saq_alloc(len + 1);
    memcpy(result, name, (size_t)len + 1);
    return result;
}

char *saq_std_hostname(unsigned long long *out_len) {
    char buffer[256];
    if (gethostname(buffer, sizeof(buffer)) != 0) {
        buffer[0] = '\0';
    }
    unsigned long long len = strlen(buffer);
    if (out_len != NULL) *out_len = len;
    char *result = (char *)saq_alloc(len + 1);
    memcpy(result, buffer, (size_t)len + 1);
    return result;
}

typedef struct SaqChannelNode {
    long long value;
    struct SaqChannelNode *next;
} SaqChannelNode;

typedef struct SaqChannel {
    pthread_mutex_t mutex;
    pthread_cond_t condition;
    SaqChannelNode *head;
    SaqChannelNode *tail;
} SaqChannel;

void *saq_std_channel_new(void) {
    SaqChannel *channel = (SaqChannel *)calloc(1, sizeof(SaqChannel));
    if (channel == NULL) {
        return NULL;
    }
    pthread_mutex_init(&channel->mutex, NULL);
    pthread_cond_init(&channel->condition, NULL);
    return channel;
}

void saq_std_channel_send(void *raw, long long value) {
    if (raw == NULL) {
        return;
    }
    SaqChannel *channel = (SaqChannel *)raw;
    SaqChannelNode *node = (SaqChannelNode *)calloc(1, sizeof(SaqChannelNode));
    if (node == NULL) {
        saq_process_abort();
    }
    node->value = value;
    pthread_mutex_lock(&channel->mutex);
    if (channel->tail == NULL) {
        channel->head = node;
        channel->tail = node;
    } else {
        channel->tail->next = node;
        channel->tail = node;
    }
    pthread_cond_signal(&channel->condition);
    pthread_mutex_unlock(&channel->mutex);
}

long long saq_std_channel_recv(void *raw) {
    if (raw == NULL) {
        return 0;
    }
    SaqChannel *channel = (SaqChannel *)raw;
    pthread_mutex_lock(&channel->mutex);
    while (channel->head == NULL) {
        pthread_cond_wait(&channel->condition, &channel->mutex);
    }
    SaqChannelNode *node = channel->head;
    channel->head = node->next;
    if (channel->head == NULL) {
        channel->tail = NULL;
    }
    pthread_mutex_unlock(&channel->mutex);
    long long value = node->value;
    free(node);
    return value;
}

typedef struct SaqAtomicI64 {
    _Atomic long long value;
} SaqAtomicI64;

void *saq_std_atomic_new(long long initial) {
    SaqAtomicI64 *atomic = (SaqAtomicI64 *)malloc(sizeof(SaqAtomicI64));
    if (atomic == NULL) {
        saq_process_abort();
    }
    atomic_init(&atomic->value, initial);
    return atomic;
}

long long saq_std_atomic_load(void *raw) {
    return atomic_load((_Atomic long long *)raw);
}

void saq_std_atomic_store(void *raw, long long value) {
    atomic_store((_Atomic long long *)raw, value);
}

long long saq_std_atomic_add(void *raw, long long value) {
    return atomic_fetch_add((_Atomic long long *)raw, value);
}

long long saq_std_atomic_swap(void *raw, long long value) {
    return atomic_exchange((_Atomic long long *)raw, value);
}

int saq_std_atomic_cas(void *raw, long long expected, long long desired) {
    long long current = expected;
    return atomic_compare_exchange_strong(
        (_Atomic long long *)raw, &current, desired);
}

long long saq_std_process_id(void) {
    return (long long)getpid();
}

long long saq_std_process_run(const char *command, unsigned long long length) {
    char *name = saq_path_copy(command, length);
    if (name == NULL) {
        return -1;
    }
    int status = system(name);
    free(name);
    if (status == -1) {
        return -1;
    }
    if (WIFEXITED(status)) {
        return (long long)WEXITSTATUS(status);
    }
    return (long long)status;
}

static char *saq_shm_name(const char *name, unsigned long long length) {
    if (length > 0 && name[0] == '/') {
        return saq_path_copy(name, length);
    }
    char *prefixed = (char *)malloc((size_t)length + 6);
    if (prefixed == NULL) {
        return NULL;
    }
    memcpy(prefixed, "/saq_", 5);
    if (length > 0) {
        memcpy(prefixed + 5, name, (size_t)length);
    }
    prefixed[length + 5] = '\0';
    return prefixed;
}

void *saq_std_shm_create(const char *name, unsigned long long length, long long size) {
    char *path = saq_shm_name(name, length);
    if (path == NULL) {
        return NULL;
    }
    int fd = shm_open(path, O_CREAT | O_RDWR, 0600);
    free(path);
    if (fd < 0) {
        return NULL;
    }
    if (ftruncate(fd, (off_t)size) != 0) {
        close(fd);
        return NULL;
    }
    void *base = mmap(NULL, (size_t)size, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
    close(fd);
    if (base == MAP_FAILED) {
        return NULL;
    }
    memset(base, 0, (size_t)size);
    return base;
}

void *saq_std_shm_open(const char *name, unsigned long long length, long long size) {
    char *path = saq_shm_name(name, length);
    if (path == NULL) {
        return NULL;
    }
    int fd = shm_open(path, O_RDWR, 0600);
    free(path);
    if (fd < 0) {
        return NULL;
    }
    void *base = mmap(NULL, (size_t)size, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
    close(fd);
    if (base == MAP_FAILED) {
        return NULL;
    }
    return base;
}

long long saq_std_shm_read(void *base, long long index) {
    if (base == NULL || index < 0) {
        return 0;
    }
    return ((long long *)base)[index];
}

void saq_std_shm_write(void *base, long long index, long long value) {
    if (base == NULL || index < 0) {
        return;
    }
    ((long long *)base)[index] = value;
}

void saq_std_shm_close(void *base, long long size) {
    if (base != NULL && size >= 0) {
        munmap(base, (size_t)size);
    }
}

void saq_std_shm_unlink(const char *name, unsigned long long length) {
    char *path = saq_shm_name(name, length);
    if (path != NULL) {
        shm_unlink(path);
        free(path);
    }
}

long long saq_std_net_connect(const char *host, unsigned long long length, long long port) {
    char *host_name = saq_path_copy(host, length);
    if (host_name == NULL) {
        return -1;
    }
    char service[16];
    snprintf(service, sizeof(service), "%lld", port);
    struct addrinfo hints;
    memset(&hints, 0, sizeof(hints));
    hints.ai_socktype = SOCK_STREAM;
    hints.ai_family = AF_UNSPEC;
    struct addrinfo *addresses = NULL;
    if (getaddrinfo(host_name, service, &hints, &addresses) != 0) {
        free(host_name);
        return -1;
    }
    free(host_name);
    long long result = -1;
    for (struct addrinfo *address = addresses; address != NULL; address = address->ai_next) {
        int fd = socket(address->ai_family, address->ai_socktype, address->ai_protocol);
        if (fd < 0) {
            continue;
        }
        if (connect(fd, address->ai_addr, address->ai_addrlen) == 0) {
            result = fd;
            break;
        }
        close(fd);
    }
    freeaddrinfo(addresses);
    return result;
}

long long saq_std_net_send(long long socket, const char *data, unsigned long long length) {
    if (socket < 0) {
        return -1;
    }
    unsigned long long sent = 0;
    while (sent < length) {
        ssize_t result = send((int)socket, data + sent, (size_t)(length - sent), 0);
        if (result <= 0) {
            return -1;
        }
        sent += (unsigned long long)result;
    }
    return (long long)sent;
}

char *saq_std_net_recv(long long socket, long long max, unsigned long long *out_len) {
    *out_len = 0;
    if (socket < 0 || max <= 0) {
        return NULL;
    }
    char *buffer = (char *)saq_alloc((unsigned long long)max);
    ssize_t received = recv((int)socket, buffer, (size_t)max, 0);
    if (received < 0) {
        saq_free(buffer);
        return NULL;
    }
    *out_len = (unsigned long long)received;
    return buffer;
}

void saq_std_net_close(long long socket) {
    if (socket >= 0) {
        close((int)socket);
    }
}

long long saq_std_net_listen(const char *host, unsigned long long length, long long port) {
    char *host_name = saq_path_copy(host, length);
    if (host_name == NULL) {
        return -1;
    }
    char service[16];
    snprintf(service, sizeof(service), "%lld", port);
    struct addrinfo hints;
    memset(&hints, 0, sizeof(hints));
    hints.ai_socktype = SOCK_STREAM;
    hints.ai_family = AF_UNSPEC;
    hints.ai_flags = AI_PASSIVE;
    struct addrinfo *addresses = NULL;
    if (getaddrinfo(host_name, service, &hints, &addresses) != 0) {
        free(host_name);
        return -1;
    }
    free(host_name);
    long long result = -1;
    for (struct addrinfo *address = addresses; address != NULL; address = address->ai_next) {
        int fd = socket(address->ai_family, address->ai_socktype, address->ai_protocol);
        if (fd < 0) {
            continue;
        }
        int reuse = 1;
        setsockopt(fd, SOL_SOCKET, SO_REUSEADDR, &reuse, sizeof(reuse));
        if (bind(fd, address->ai_addr, address->ai_addrlen) == 0
            && listen(fd, 128) == 0) {
            result = fd;
            break;
        }
        close(fd);
    }
    freeaddrinfo(addresses);
    return result;
}

long long saq_std_net_accept(long long socket) {
    if (socket < 0) {
        return -1;
    }
    int fd = accept((int)socket, NULL, NULL);
    return fd < 0 ? -1 : (long long)fd;
}

long long saq_std_udp_socket(void) {
    int fd = socket(AF_INET, SOCK_DGRAM, 0);
    return fd < 0 ? -1 : (long long)fd;
}

long long saq_std_udp_bind(const char *host, unsigned long long length, long long port) {
    char *host_name = saq_path_copy(host, length);
    if (host_name == NULL) {
        return -1;
    }
    char service[16];
    snprintf(service, sizeof(service), "%lld", port);
    struct addrinfo hints;
    memset(&hints, 0, sizeof(hints));
    hints.ai_socktype = SOCK_DGRAM;
    hints.ai_family = AF_UNSPEC;
    hints.ai_flags = AI_PASSIVE;
    struct addrinfo *addresses = NULL;
    if (getaddrinfo(host_name, service, &hints, &addresses) != 0) {
        free(host_name);
        return -1;
    }
    free(host_name);
    long long result = -1;
    for (struct addrinfo *address = addresses; address != NULL; address = address->ai_next) {
        int fd = socket(address->ai_family, address->ai_socktype, address->ai_protocol);
        if (fd < 0) {
            continue;
        }
        if (bind(fd, address->ai_addr, address->ai_addrlen) == 0) {
            result = fd;
            break;
        }
        close(fd);
    }
    freeaddrinfo(addresses);
    return result;
}

long long saq_std_udp_send(long long socket, const char *host, unsigned long long host_len, long long port, const char *data, unsigned long long data_len) {
    if (socket < 0) {
        return -1;
    }
    char *host_name = saq_path_copy(host, host_len);
    if (host_name == NULL) {
        return -1;
    }
    char service[16];
    snprintf(service, sizeof(service), "%lld", port);
    struct addrinfo hints;
    memset(&hints, 0, sizeof(hints));
    hints.ai_socktype = SOCK_DGRAM;
    hints.ai_family = AF_UNSPEC;
    struct addrinfo *addresses = NULL;
    if (getaddrinfo(host_name, service, &hints, &addresses) != 0) {
        free(host_name);
        return -1;
    }
    free(host_name);
    long long result = -1;
    for (struct addrinfo *address = addresses; address != NULL; address = address->ai_next) {
        ssize_t sent = sendto((int)socket, data, (size_t)data_len, 0, address->ai_addr, address->ai_addrlen);
        if (sent >= 0) {
            result = (long long)sent;
            break;
        }
    }
    freeaddrinfo(addresses);
    return result;
}

char *saq_std_udp_recv(long long socket, long long max, unsigned long long *out_len) {
    *out_len = 0;
    if (socket < 0 || max <= 0) {
        return NULL;
    }
    char *buffer = (char *)saq_alloc((unsigned long long)max);
    ssize_t received = recvfrom((int)socket, buffer, (size_t)max, 0, NULL, NULL);
    if (received < 0) {
        saq_free(buffer);
        return NULL;
    }
    *out_len = (unsigned long long)received;
    return buffer;
}

void saq_std_udp_close(long long socket) {
    if (socket >= 0) {
        close((int)socket);
    }
}

long long saq_std_net_set_nonblocking(long long socket, long long enabled) {
    if (socket < 0) {
        return -1;
    }
    int flags = fcntl((int)socket, F_GETFL, 0);
    if (flags < 0) {
        return -1;
    }
    if (enabled) {
        flags |= O_NONBLOCK;
    } else {
        flags &= ~O_NONBLOCK;
    }
    return fcntl((int)socket, F_SETFL, flags) == 0 ? 1 : -1;
}

long long saq_std_net_wait(long long socket, long long timeout_ms, long long writable) {
    if (socket < 0) {
        return -1;
    }
    struct pollfd descriptor;
    memset(&descriptor, 0, sizeof(descriptor));
    descriptor.fd = (int)socket;
    descriptor.events = writable ? POLLOUT : POLLIN;
    int result = poll(&descriptor, 1, timeout_ms < 0 ? -1 : (int)timeout_ms);
    if (result < 0) {
        return -1;
    }
    return result == 0 ? 0 : 1;
}

long long saq_std_net_try_send(long long socket, const char *data, unsigned long long length) {
    if (socket < 0) {
        return -1;
    }
    ssize_t result = send((int)socket, data, (size_t)length, 0);
    if (result >= 0) {
        return (long long)result;
    }
    if (errno == EAGAIN || errno == EWOULDBLOCK) {
        return -2;
    }
    return -1;
}

char *saq_std_net_try_recv(long long socket, long long max, unsigned long long *out_len) {
    *out_len = 0;
    if (socket < 0 || max <= 0) {
        return NULL;
    }
    char *buffer = (char *)saq_alloc((unsigned long long)max);
    ssize_t received = recv((int)socket, buffer, (size_t)max, 0);
    if (received <= 0) {
        saq_free(buffer);
        return NULL;
    }
    *out_len = (unsigned long long)received;
    return buffer;
}

long long saq_std_net_connect_timeout(
    const char *host,
    unsigned long long length,
    long long port,
    long long timeout_ms
) {
    char *host_name = saq_path_copy(host, length);
    if (host_name == NULL) {
        return -1;
    }
    char service[16];
    snprintf(service, sizeof(service), "%lld", port);
    struct addrinfo hints;
    memset(&hints, 0, sizeof(hints));
    hints.ai_socktype = SOCK_STREAM;
    hints.ai_family = AF_UNSPEC;
    struct addrinfo *addresses = NULL;
    if (getaddrinfo(host_name, service, &hints, &addresses) != 0) {
        free(host_name);
        return -1;
    }
    free(host_name);
    long long result = -1;
    for (struct addrinfo *address = addresses; address != NULL; address = address->ai_next) {
        int fd = socket(address->ai_family, address->ai_socktype, address->ai_protocol);
        if (fd < 0) {
            continue;
        }
        int flags = fcntl(fd, F_GETFL, 0);
        if (flags < 0 || fcntl(fd, F_SETFL, flags | O_NONBLOCK) < 0) {
            close(fd);
            continue;
        }
        if (connect(fd, address->ai_addr, address->ai_addrlen) != 0
            && errno != EINPROGRESS) {
            close(fd);
            continue;
        }
        struct pollfd descriptor;
        memset(&descriptor, 0, sizeof(descriptor));
        descriptor.fd = fd;
        descriptor.events = POLLOUT;
        int ready = poll(&descriptor, 1, timeout_ms < 0 ? -1 : (int)timeout_ms);
        if (ready <= 0) {
            close(fd);
            continue;
        }
        int error = 0;
        socklen_t error_len = sizeof(error);
        if (getsockopt(fd, SOL_SOCKET, SO_ERROR, &error, &error_len) != 0 || error != 0) {
            close(fd);
            continue;
        }
        fcntl(fd, F_SETFL, flags);
        result = fd;
        break;
    }
    freeaddrinfo(addresses);
    return result;
}

#if defined(__APPLE__)
static dispatch_queue_t saq_tls_callbacks(void);

typedef struct SaqTlsSession {
    nw_connection_t connection;
    char *server_name;
    dispatch_queue_t queue;
    dispatch_semaphore_t ready;
    int state;
} SaqTlsSession;

typedef struct SaqTlsListener {
    nw_listener_t listener;
    SecIdentityRef identity_ref;
    sec_identity_t identity;
    dispatch_queue_t queue;
    pthread_mutex_t lock;
    pthread_cond_t wake;
    SaqTlsSession *pending[64];
    int pending_count;
} SaqTlsListener;

static SaqTlsSession *saq_tls_session_new(nw_connection_t connection) {
    SaqTlsSession *session = (SaqTlsSession *)calloc(1, sizeof(SaqTlsSession));
    if (session == NULL) {
        return NULL;
    }
    session->connection = connection;
    nw_retain(connection);
    session->queue = saq_tls_callbacks();
    dispatch_retain(session->queue);
    session->ready = dispatch_semaphore_create(0);
    return session;
}

static void saq_tls_session_watch(SaqTlsSession *session) {
    nw_connection_set_state_changed_handler(
        session->connection,
        ^(nw_connection_state_t state, nw_error_t error) {
            (void)error;
            if (state == nw_connection_state_ready) {
                session->state = 1;
                dispatch_semaphore_signal(session->ready);
            } else if (state == nw_connection_state_failed
                       || state == nw_connection_state_cancelled
                       || (state == nw_connection_state_waiting && error != NULL)) {
                session->state = -1;
                dispatch_semaphore_signal(session->ready);
            }
        }
    );
    nw_connection_set_queue(session->connection, session->queue);
    nw_connection_start(session->connection);
}

static void saq_tls_session_free(SaqTlsSession *session) {
    if (session == NULL) {
        return;
    }
    dispatch_queue_t queue = session->queue;
    if (session->connection != NULL) {
        nw_connection_set_state_changed_handler(session->connection, NULL);
        nw_connection_cancel(session->connection);
        nw_release(session->connection);
        session->connection = NULL;
    }
    session->state = -1;
    if (queue != NULL) {
        dispatch_async(queue, ^{
            if (session->ready != NULL) {
                dispatch_release(session->ready);
            }
            free(session->server_name);
            free(session);
        });
        dispatch_release(queue);
    } else {
        free(session->server_name);
        free(session);
    }
}

static int saq_tls_session_wait(SaqTlsSession *session, long long timeout_ms) {
    dispatch_time_t deadline = timeout_ms < 0
        ? DISPATCH_TIME_FOREVER
        : dispatch_time(DISPATCH_TIME_NOW, (int64_t)timeout_ms * 1000000LL);
    if (dispatch_semaphore_wait(session->ready, deadline) != 0) {
        return -2;
    }
    return session->state;
}

static dispatch_queue_t saq_tls_callback_queue;
static pthread_once_t saq_tls_callback_once = PTHREAD_ONCE_INIT;

static void saq_tls_callback_init(void) {
    saq_tls_callback_queue = dispatch_queue_create(
        "saq.tls.callback",
        DISPATCH_QUEUE_SERIAL
    );
}

static dispatch_queue_t saq_tls_callbacks(void) {
    pthread_once(&saq_tls_callback_once, saq_tls_callback_init);
    return dispatch_get_global_queue(QOS_CLASS_DEFAULT, 0);
}

extern const CFStringRef kSecImportToMemoryOnly __attribute__((weak_import));

static SecIdentityRef saq_tls_load_identity(const char *path, const char *password) {
    FILE *f = fopen(path, "rb");
    if (!f) return NULL;
    fseek(f, 0, SEEK_END); long n = ftell(f); fseek(f, 0, SEEK_SET);
    void *buf = malloc(n); fread(buf, 1, n, f); fclose(f);
    CFDataRef data = CFDataCreate(NULL, buf, n); free(buf);
    CFMutableDictionaryRef opts = CFDictionaryCreateMutable(NULL, 0, &kCFTypeDictionaryKeyCallBacks, &kCFTypeDictionaryValueCallBacks);
    CFStringRef pw = CFStringCreateWithCString(NULL, password, kCFStringEncodingUTF8);
    CFDictionarySetValue(opts, kSecImportExportPassphrase, pw);
    if (kSecImportToMemoryOnly != NULL) {
        CFDictionarySetValue(opts, kSecImportToMemoryOnly, kCFBooleanTrue);
    }
    CFArrayRef items = NULL;
    OSStatus st = SecPKCS12Import(data, opts, &items);
    CFRelease(data); CFRelease(opts); CFRelease(pw);
    if (st != 0 || !items || CFArrayGetCount(items) == 0) return NULL;
    CFDictionaryRef d = CFArrayGetValueAtIndex(items, 0);
    SecIdentityRef id = (SecIdentityRef)CFDictionaryGetValue(d, kSecImportItemIdentity);
    if (id) CFRetain(id);
    CFRelease(items);
    return id;
}

long long saq_std_tls_connect(
    const char *host,
    unsigned long long length,
    long long port,
    const char *server_name,
    unsigned long long server_name_length,
    long long insecure,
    long long timeout_ms
) {
    char *host_name = saq_path_copy(host, length);
    if (host_name == NULL) {
        return -1;
    }
    char *name = server_name_length == 0
        ? NULL
        : saq_path_copy(server_name, server_name_length);
    char service[16];
    snprintf(service, sizeof(service), "%lld", port);
    nw_endpoint_t endpoint = nw_endpoint_create_host(host_name, service);
    nw_parameters_t parameters = nw_parameters_create_secure_tcp(
        ^(nw_protocol_options_t tls) {
            sec_protocol_options_t security = nw_tls_copy_sec_protocol_options(tls);
            if (name != NULL) {
                sec_protocol_options_set_tls_server_name(security, name);
            }
            sec_protocol_options_set_min_tls_protocol_version(
                security,
                tls_protocol_version_TLSv12
            );
            sec_protocol_options_set_verify_block(
                security,
                ^(sec_protocol_metadata_t metadata,
                  sec_trust_t trust,
                  sec_protocol_verify_complete_t complete) {
                    (void)metadata;
                    if (insecure) {
                        complete(true);
                        return;
                    }
                    SecTrustRef trust_ref = sec_trust_copy_ref(trust);
                    if (trust_ref == NULL) {
                        complete(false);
                        return;
                    }
                    CFErrorRef error = NULL;
                    bool trusted = SecTrustEvaluateWithError(trust_ref, &error);
                    if (error != NULL) {
                        CFRelease(error);
                    }
                    CFRelease(trust_ref);
                    complete(trusted);
                },
                dispatch_get_global_queue(QOS_CLASS_DEFAULT, 0)
            );
        },
        NW_PARAMETERS_DEFAULT_CONFIGURATION
    );
    if (endpoint == NULL || parameters == NULL) {
        free(host_name);
        free(name);
        return -1;
    }
    nw_connection_t connection = nw_connection_create(endpoint, parameters);
    nw_release(endpoint);
    nw_release(parameters);
    if (connection == NULL) {
        free(host_name);
        free(name);
        return -1;
    }
    SaqTlsSession *session = saq_tls_session_new(connection);
    if (session == NULL) {
        nw_release(connection);
        free(host_name);
        free(name);
        return -1;
    }
    nw_release(connection);
    session->server_name = name;
    free(host_name);
    saq_tls_session_watch(session);
    if (saq_tls_session_wait(session, timeout_ms) != 1) {
        saq_tls_session_free(session);
        return -1;
    }
    return (long long)(intptr_t)session;
}

long long saq_std_tls_server(
    const char *host,
    unsigned long long length,
    long long port,
    const char *p12_path,
    unsigned long long p12_length,
    const char *password,
    unsigned long long password_length
) {
    char *host_name = saq_path_copy(host, length);
    char *path = saq_path_copy(p12_path, p12_length);
    char *passphrase = saq_path_copy(password, password_length);
    if (host_name == NULL || path == NULL || passphrase == NULL) {
        free(host_name);
        free(path);
        free(passphrase);
        return -1;
    }
    SecIdentityRef identity = saq_tls_load_identity(path, passphrase);
    free(path);
    free(passphrase);
    if (identity == NULL) {
        free(host_name);
        return -1;
    }
    sec_identity_t security_identity = sec_identity_create(identity);
    if (security_identity == NULL) {
        CFRelease(identity);
        free(host_name);
        return -1;
    }
    char service[16];
    snprintf(service, sizeof(service), "%lld", port);
    nw_parameters_t parameters = nw_parameters_create_secure_tcp(
        ^(nw_protocol_options_t tls) {
            sec_protocol_options_t security = nw_tls_copy_sec_protocol_options(tls);
            sec_protocol_options_set_local_identity(security, security_identity);
            sec_protocol_options_set_min_tls_protocol_version(
                security,
                tls_protocol_version_TLSv12
            );
        },
        NW_PARAMETERS_DEFAULT_CONFIGURATION
    );
    nw_endpoint_t endpoint = nw_endpoint_create_host(host_name, service);
    free(host_name);
    if (parameters == NULL || endpoint == NULL) {
        return -1;
    }
    nw_parameters_set_local_endpoint(parameters, endpoint);
    nw_listener_t listener = nw_listener_create(parameters);
    if (listener == NULL) {
        nw_release(security_identity);
        return -1;
    }
    SaqTlsListener *state = (SaqTlsListener *)calloc(1, sizeof(SaqTlsListener));
    if (state == NULL) {
        nw_release(listener);
        nw_release(security_identity);
        return -1;
    }
    state->listener = listener;
    state->identity_ref = identity;
    state->identity = security_identity;
    state->queue = saq_tls_callbacks();
    dispatch_retain(state->queue);
    pthread_mutex_init(&state->lock, NULL);
    pthread_cond_init(&state->wake, NULL);
    dispatch_semaphore_t ready = dispatch_semaphore_create(0);
    __block int listening = 0;
    nw_listener_set_queue(listener, state->queue);
    nw_listener_set_new_connection_handler(listener, ^(nw_connection_t connection) {
        SaqTlsSession *session = saq_tls_session_new(connection);
        if (session == NULL) {
            nw_connection_cancel(connection);
            return;
        }
        saq_tls_session_watch(session);
        pthread_mutex_lock(&state->lock);
        if (state->pending_count < 64) {
            state->pending[state->pending_count++] = session;
            pthread_cond_signal(&state->wake);
        } else {
            pthread_mutex_unlock(&state->lock);
            saq_tls_session_free(session);
            return;
        }
        pthread_mutex_unlock(&state->lock);
    });
    nw_listener_set_state_changed_handler(
        listener,
        ^(nw_listener_state_t listener_state, nw_error_t error) {
            (void)error;
            if (listener_state == nw_listener_state_ready) {
                listening = 1;
                dispatch_semaphore_signal(ready);
            } else if (listener_state == nw_listener_state_failed) {
                listening = -1;
                dispatch_semaphore_signal(ready);
            }
        }
    );
    nw_listener_start(listener);
    dispatch_semaphore_wait(ready, DISPATCH_TIME_FOREVER);
    nw_listener_set_state_changed_handler(listener, NULL);
    dispatch_release(ready);
    if (listening != 1) {
        nw_listener_cancel(listener);
        nw_release(listener);
        nw_release(state->identity);
        CFRelease(state->identity_ref);
        dispatch_release(state->queue);
        pthread_mutex_destroy(&state->lock);
        pthread_cond_destroy(&state->wake);
        free(state);
        return -1;
    }
    return (long long)(intptr_t)state;
}

long long saq_std_tls_accept(long long handle, long long timeout_ms) {
    SaqTlsListener *state = (SaqTlsListener *)(intptr_t)handle;
    if (handle <= 0 || state == NULL) {
        return -1;
    }
    pthread_mutex_lock(&state->lock);
    while (state->pending_count == 0) {
        pthread_cond_wait(&state->wake, &state->lock);
    }
    SaqTlsSession *session = state->pending[0];
    for (int index = 1; index < state->pending_count; index++) {
        state->pending[index - 1] = state->pending[index];
    }
    state->pending_count -= 1;
    pthread_mutex_unlock(&state->lock);
    if (saq_tls_session_wait(session, timeout_ms) != 1) {
        saq_tls_session_free(session);
        return -1;
    }
    return (long long)(intptr_t)session;
}

long long saq_std_tls_send(long long handle, const char *data, unsigned long long length) {
    SaqTlsSession *session = (SaqTlsSession *)(intptr_t)handle;
    if (handle <= 0 || session == NULL) {
        return -1;
    }
    dispatch_semaphore_t done = dispatch_semaphore_create(0);
    __block int ok = 0;
    dispatch_data_t payload = dispatch_data_create(
        data,
        (size_t)length,
        NULL,
        DISPATCH_DATA_DESTRUCTOR_DEFAULT
    );
    nw_connection_send(
        session->connection,
        payload,
        NW_CONNECTION_DEFAULT_MESSAGE_CONTEXT,
        true,
        ^(nw_error_t error) {
            ok = error == NULL;
            dispatch_semaphore_signal(done);
        }
    );
    dispatch_semaphore_wait(done, DISPATCH_TIME_FOREVER);
    dispatch_release(done);
    dispatch_release(payload);
    return ok ? (long long)length : -1;
}

char *saq_std_tls_recv(long long handle, long long max, unsigned long long *out_len) {
    *out_len = 0;
    SaqTlsSession *session = (SaqTlsSession *)(intptr_t)handle;
    if (handle <= 0 || session == NULL || max <= 0) {
        return NULL;
    }
    dispatch_semaphore_t done = dispatch_semaphore_create(0);
    __block char *buffer = NULL;
    __block unsigned long long size = 0;
    nw_connection_receive(
        session->connection,
        1,
        (uint32_t)max,
        ^(dispatch_data_t content,
          nw_content_context_t context,
          bool is_complete,
          nw_error_t error) {
            (void)context;
            (void)is_complete;
            (void)error;
            if (content != NULL) {
                size_t content_size = dispatch_data_get_size(content);
                char *copy = (char *)saq_alloc((unsigned long long)content_size);
                if (copy != NULL) {
                    dispatch_data_apply(
                        content,
                        ^bool(dispatch_data_t region,
                              size_t offset,
                              const void *bytes,
                              size_t region_size) {
                            (void)region;
                            memcpy(copy + offset, bytes, region_size);
                            return true;
                        }
                    );
                    buffer = copy;
                    size = (unsigned long long)content_size;
                }
            }
            dispatch_semaphore_signal(done);
        }
    );
    dispatch_semaphore_wait(done, DISPATCH_TIME_FOREVER);
    dispatch_release(done);
    *out_len = size;
    return buffer;
}

void saq_std_tls_close(long long handle) {
    if (handle > 0) {
        saq_tls_session_free((SaqTlsSession *)(intptr_t)handle);
    }
}

void saq_std_tls_listener_close(long long handle) {
    SaqTlsListener *state = (SaqTlsListener *)(intptr_t)handle;
    if (handle <= 0 || state == NULL) {
        return;
    }
    if (state->listener != NULL) {
        nw_listener_set_new_connection_handler(state->listener, NULL);
        nw_listener_set_state_changed_handler(state->listener, NULL);
        nw_listener_cancel(state->listener);
        nw_release(state->listener);
        state->listener = NULL;
    }
    if (state->identity != NULL) {
        nw_release(state->identity);
        state->identity = NULL;
    }
    if (state->identity_ref != NULL) {
        CFRelease(state->identity_ref);
        state->identity_ref = NULL;
    }
    dispatch_queue_t queue = state->queue;
    if (queue != NULL) {
        dispatch_async(queue, ^{
            for (int index = 0; index < state->pending_count; index++) {
                saq_tls_session_free(state->pending[index]);
            }
            state->pending_count = 0;
            pthread_mutex_destroy(&state->lock);
            pthread_cond_destroy(&state->wake);
            free(state);
        });
        dispatch_release(queue);
    } else {
        free(state);
    }
}
#else
long long saq_std_tls_connect(
    const char *host,
    unsigned long long length,
    long long port,
    const char *server_name,
    unsigned long long server_name_length,
    long long insecure,
    long long timeout_ms
) {
    (void)host;
    (void)length;
    (void)port;
    (void)server_name;
    (void)server_name_length;
    (void)insecure;
    (void)timeout_ms;
    return -1;
}

long long saq_std_tls_server(
    const char *host,
    unsigned long long length,
    long long port,
    const char *p12_path,
    unsigned long long p12_length,
    const char *password,
    unsigned long long password_length
) {
    (void)host;
    (void)length;
    (void)port;
    (void)p12_path;
    (void)p12_length;
    (void)password;
    (void)password_length;
    return -1;
}

long long saq_std_tls_accept(long long handle, long long timeout_ms) {
    (void)handle;
    (void)timeout_ms;
    return -1;
}

long long saq_std_tls_send(long long handle, const char *data, unsigned long long length) {
    (void)handle;
    (void)data;
    (void)length;
    return -1;
}

char *saq_std_tls_recv(long long handle, long long max, unsigned long long *out_len) {
    (void)handle;
    (void)max;
    *out_len = 0;
    return NULL;
}

void saq_std_tls_close(long long handle) {
    (void)handle;
}

void saq_std_tls_listener_close(long long handle) {
    (void)handle;
}
#endif
#endif

double saq_sqrt_f64(double value) { return __builtin_sqrt(value); }
float saq_sqrt_f32(float value) { return __builtin_sqrtf(value); }
double saq_floor_f64(double value) { return __builtin_floor(value); }
float saq_floor_f32(float value) { return __builtin_floorf(value); }
double saq_ceil_f64(double value) { return __builtin_ceil(value); }
float saq_ceil_f32(float value) { return __builtin_ceilf(value); }
double saq_fabs_f64(double value) { return __builtin_fabs(value); }
float saq_fabs_f32(float value) { return __builtin_fabsf(value); }
