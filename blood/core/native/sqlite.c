// A narrow ABI over the system libsqlite3: handles are opaque integers and text crosses as
// pointer + length, so Blood never holds a C pointer. Every handle is opened FULLMUTEX.
#include <sqlite3.h>
#include <stddef.h>
#include <stdint.h>
#include <string.h>

#define DB(h) ((sqlite3 *)(uintptr_t)(h))
#define ST(h) ((sqlite3_stmt *)(uintptr_t)(h))

// Returns a handle even when opening failed, so the caller can read the error and close it.
uint64_t refill_sql_open(const uint8_t *path, size_t len, int32_t *ok) {
    char name[4096];
    *ok = 0;
    if (len >= sizeof name) return 0;
    memcpy(name, path, len);
    name[len] = 0;
    sqlite3 *db = NULL;
    int flags = SQLITE_OPEN_READWRITE | SQLITE_OPEN_CREATE | SQLITE_OPEN_FULLMUTEX;
    *ok = sqlite3_open_v2(name, &db, flags, NULL) == SQLITE_OK;
    return (uint64_t)(uintptr_t)db;
}

void refill_sql_close(uint64_t db) { sqlite3_close_v2(DB(db)); }

int32_t refill_sql_busy_timeout(uint64_t db, int32_t ms) { return sqlite3_busy_timeout(DB(db), ms) == SQLITE_OK; }

// Prepares the first statement of `sql`; `used` is how many bytes it took. Returns 0 on an error
// (`ok` false) or when only whitespace is left.
uint64_t refill_sql_prepare(uint64_t db, const uint8_t *sql, size_t len, uint64_t *used, int32_t *ok) {
    sqlite3_stmt *st = NULL;
    const char *tail = (const char *)sql;
    *ok = sqlite3_prepare_v2(DB(db), (const char *)sql, (int)len, &st, &tail) == SQLITE_OK;
    *used = (uint64_t)(tail - (const char *)sql);
    return (uint64_t)(uintptr_t)st;
}

int32_t refill_sql_bind_text(uint64_t st, int32_t i, const uint8_t *text, size_t len) {
    return sqlite3_bind_text(ST(st), i, len ? (const char *)text : "", (int)len, SQLITE_TRANSIENT) == SQLITE_OK;
}
int32_t refill_sql_bind_int(uint64_t st, int32_t i, int64_t n) { return sqlite3_bind_int64(ST(st), i, n) == SQLITE_OK; }
int32_t refill_sql_bind_null(uint64_t st, int32_t i) { return sqlite3_bind_null(ST(st), i) == SQLITE_OK; }

// 1: a row is ready, 0: done, -1: failed.
int32_t refill_sql_step(uint64_t st) {
    int rc = sqlite3_step(ST(st));
    return rc == SQLITE_ROW ? 1 : rc == SQLITE_DONE ? 0 : -1;
}
void refill_sql_finalize(uint64_t st) { sqlite3_finalize(ST(st)); }

int32_t refill_sql_is_null(uint64_t st, int32_t i) { return sqlite3_column_type(ST(st), i) == SQLITE_NULL; }
int64_t refill_sql_int(uint64_t st, int32_t i) { return sqlite3_column_int64(ST(st), i); }

// Copies up to `cap` bytes and returns the full length.
static uint64_t copy_out(const void *src, size_t n, uint8_t *out, size_t cap) {
    if (src && n && cap) memcpy(out, src, n < cap ? n : cap);
    return src ? n : 0;
}
uint64_t refill_sql_text(uint64_t st, int32_t i, uint8_t *out, size_t cap) {
    const unsigned char *text = sqlite3_column_text(ST(st), i);
    return copy_out(text, (size_t)sqlite3_column_bytes(ST(st), i), out, cap);
}
uint64_t refill_sql_error(uint64_t db, uint8_t *out, size_t cap) {
    const char *msg = db ? sqlite3_errmsg(DB(db)) : "out of memory or path too long";
    return copy_out(msg, strlen(msg), out, cap);
}
int64_t refill_sql_last_id(uint64_t db) { return sqlite3_last_insert_rowid(DB(db)); }
