/*
 * capi_common.h — Shared C11 utilities for external C-API deterministic test suites.
 *
 * Compiles cleanly under GCC and Clang (`-std=c11 -Wall -Wextra -Werror`) against:
 *   - libluagee_capi (.so and .a) with -DHARNESS_LUAGEE=1
 *   - Reference LuaJIT 2.1 (libluajit.a, jit.off()) with -DHARNESS_REF_LUAJIT=1
 *   - Reference PUC Lua 5.1.5 (liblua.a) with -DHARNESS_REF_LUA51=1
 */

#ifndef LUAGEE_CAPI_COMMON_H
#define LUAGEE_CAPI_COMMON_H

#include <math.h>
#include <stdarg.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#define CAPI_CHECK(cond)                                                               \
    do {                                                                               \
        if (!(cond)) {                                                                 \
            fprintf(stderr, "FATAL: check failed at %s:%d: %s\n",                      \
                    __FILE__, __LINE__, #cond);                                        \
            exit(1);                                                                   \
        }                                                                              \
    } while (0)

#include "lua.h"
#include "lauxlib.h"
#include "lualib.h"

#ifdef HARNESS_LUAGEE
#include "luagee_capi.h"
#endif

#ifndef LUA_OK
#define LUA_OK 0
#endif

/* -------------------------------------------------------------------------
 * Minimal FIPS 180-4 SHA-256 (self-contained, zero external dependencies)
 * ------------------------------------------------------------------------- */

typedef struct capi_sha256_ctx {
    uint32_t state[8];
    uint64_t bitlen;
    uint8_t data[64];
    size_t datalen;
} capi_sha256_ctx;

static const uint32_t CAPI_SHA256_K[64] = {
    0x428a2f98u, 0x71374491u, 0xb5c0fbcfu, 0xe9b5dba5u,
    0x3956c25bu, 0x59f111f1u, 0x923f82a4u, 0xab1c5ed5u,
    0xd807aa98u, 0x12835b01u, 0x243185beu, 0x550c7dc3u,
    0x72be5d74u, 0x80deb1feu, 0x9bdc06a7u, 0xc19bf174u,
    0xe49b69c1u, 0xefbe4786u, 0x0fc19dc6u, 0x240ca1ccu,
    0x2de92c6fu, 0x4a7484aau, 0x5cb0a9dcu, 0x76f988dau,
    0x983e5152u, 0xa831c66du, 0xb00327c8u, 0xbf597fc7u,
    0xc6e00bf3u, 0xd5a79147u, 0x06ca6351u, 0x14292967u,
    0x27b70a85u, 0x2e1b2138u, 0x4d2c6dfcu, 0x53380d13u,
    0x650a7354u, 0x766a0abbu, 0x81c2c92eu, 0x92722c85u,
    0xa2bfe8a1u, 0xa81a664bu, 0xc24b8b70u, 0xc76c51a3u,
    0xd192e819u, 0xd6990624u, 0xf40e3585u, 0x106aa070u,
    0x19a4c116u, 0x1e376c08u, 0x2748774cu, 0x34b0bcb5u,
    0x391c0cb3u, 0x4ed8aa4au, 0x5b9cca4fu, 0x682e6ff3u,
    0x748f82eeu, 0x78a5636fu, 0x84c87814u, 0x8cc70208u,
    0x90befffau, 0xa4506cebu, 0xbef9a3f7u, 0xc67178f2u
};

static inline uint32_t capi_rotr32(uint32_t x, unsigned n) {
    return (x >> n) | (x << (32u - n));
}

static void capi_sha256_transform(capi_sha256_ctx *ctx, const uint8_t block[64]) {
    uint32_t w[64];
    for (int i = 0; i < 16; ++i) {
        w[i] = ((uint32_t)block[i * 4] << 24) |
               ((uint32_t)block[i * 4 + 1] << 16) |
               ((uint32_t)block[i * 4 + 2] << 8) |
               ((uint32_t)block[i * 4 + 3]);
    }
    for (int i = 16; i < 64; ++i) {
        uint32_t s0 = capi_rotr32(w[i - 15], 7) ^ capi_rotr32(w[i - 15], 18) ^ (w[i - 15] >> 3);
        uint32_t s1 = capi_rotr32(w[i - 2], 17) ^ capi_rotr32(w[i - 2], 19) ^ (w[i - 2] >> 10);
        w[i] = w[i - 16] + s0 + w[i - 7] + s1;
    }

    uint32_t a = ctx->state[0];
    uint32_t b = ctx->state[1];
    uint32_t c = ctx->state[2];
    uint32_t d = ctx->state[3];
    uint32_t e = ctx->state[4];
    uint32_t f = ctx->state[5];
    uint32_t g = ctx->state[6];
    uint32_t h = ctx->state[7];

    for (int i = 0; i < 64; ++i) {
        uint32_t S1 = capi_rotr32(e, 6) ^ capi_rotr32(e, 11) ^ capi_rotr32(e, 25);
        uint32_t ch = (e & f) ^ ((~e) & g);
        uint32_t t1 = h + S1 + ch + CAPI_SHA256_K[i] + w[i];
        uint32_t S0 = capi_rotr32(a, 2) ^ capi_rotr32(a, 13) ^ capi_rotr32(a, 22);
        uint32_t maj = (a & b) ^ (a & c) ^ (b & c);
        uint32_t t2 = S0 + maj;

        h = g;
        g = f;
        f = e;
        e = d + t1;
        d = c;
        c = b;
        b = a;
        a = t1 + t2;
    }

    ctx->state[0] += a;
    ctx->state[1] += b;
    ctx->state[2] += c;
    ctx->state[3] += d;
    ctx->state[4] += e;
    ctx->state[5] += f;
    ctx->state[6] += g;
    ctx->state[7] += h;
}

static void capi_sha256_init(capi_sha256_ctx *ctx) {
    ctx->state[0] = 0x6a09e667u;
    ctx->state[1] = 0xbb67ae85u;
    ctx->state[2] = 0x3c6ef372u;
    ctx->state[3] = 0xa54ff53au;
    ctx->state[4] = 0x510e527fu;
    ctx->state[5] = 0x9b05688cu;
    ctx->state[6] = 0x1f83d9abu;
    ctx->state[7] = 0x5be0cd19u;
    ctx->bitlen = 0;
    ctx->datalen = 0;
}

static void capi_sha256_update(capi_sha256_ctx *ctx, const void *buf, size_t len) {
    const uint8_t *p = (const uint8_t *)buf;
    for (size_t i = 0; i < len; ++i) {
        ctx->data[ctx->datalen++] = p[i];
        if (ctx->datalen == 64) {
            capi_sha256_transform(ctx, ctx->data);
            ctx->bitlen += 512;
            ctx->datalen = 0;
        }
    }
}

static void capi_sha256_final(capi_sha256_ctx *ctx, uint8_t hash[32]) {
    size_t i = ctx->datalen;
    ctx->bitlen += (uint64_t)ctx->datalen * 8u;

    ctx->data[i++] = 0x80u;
    if (i > 56) {
        while (i < 64) {
            ctx->data[i++] = 0;
        }
        capi_sha256_transform(ctx, ctx->data);
        i = 0;
    }
    while (i < 56) {
        ctx->data[i++] = 0;
    }

    for (int j = 0; j < 8; ++j) {
        ctx->data[63 - j] = (uint8_t)(ctx->bitlen >> (j * 8));
    }
    capi_sha256_transform(ctx, ctx->data);

    for (int j = 0; j < 8; ++j) {
        hash[j * 4]     = (uint8_t)(ctx->state[j] >> 24);
        hash[j * 4 + 1] = (uint8_t)(ctx->state[j] >> 16);
        hash[j * 4 + 2] = (uint8_t)(ctx->state[j] >> 8);
        hash[j * 4 + 3] = (uint8_t)(ctx->state[j]);
    }
}

static void capi_sha256_hex(capi_sha256_ctx *ctx, char out_hex[65]) {
    static const char hex[] = "0123456789abcdef";
    uint8_t digest[32];
    capi_sha256_final(ctx, digest);
    for (int i = 0; i < 32; ++i) {
        out_hex[i * 2]     = hex[digest[i] >> 4];
        out_hex[i * 2 + 1] = hex[digest[i] & 0x0f];
    }
    out_hex[64] = '\0';
}

static void capi_sha256_selftest(void) {
    capi_sha256_ctx c;
    char hex[65];

    capi_sha256_init(&c);
    capi_sha256_hex(&c, hex);
    CAPI_CHECK(strcmp(hex, "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855") == 0);

    capi_sha256_init(&c);
    capi_sha256_update(&c, "abc", 3);
    capi_sha256_hex(&c, hex);
    CAPI_CHECK(strcmp(hex, "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad") == 0);
}

/* -------------------------------------------------------------------------
 * Transcript hasher (streams formatted events directly into SHA-256)
 * ------------------------------------------------------------------------- */

typedef struct capi_transcript {
    capi_sha256_ctx sha;
    uint64_t events;
    int verbose;
} capi_transcript;

static void capi_transcript_init(capi_transcript *t, int verbose) {
    capi_sha256_init(&t->sha);
    t->events = 0;
    t->verbose = verbose;
}

static void capi_transcript_logf(capi_transcript *t, const char *fmt, ...) {
    char buf[4096];
    va_list ap;
    va_start(ap, fmt);
    int n = vsnprintf(buf, sizeof(buf), fmt, ap);
    va_end(ap);
    if (n < 0) {
        return;
    }
    size_t len = (size_t)n;
    if (len >= sizeof(buf)) {
        len = sizeof(buf) - 1;
    }
    capi_sha256_update(&t->sha, buf, len);
    capi_sha256_update(&t->sha, "\n", 1);
    t->events += 1;
    if (t->verbose) {
        fprintf(stderr, "[trace] %.*s\n", (int)len, buf);
    }
}

static void capi_transcript_finish(capi_transcript *t, char out_hex[65]) {
    capi_sha256_hex(&t->sha, out_hex);
}

/* -------------------------------------------------------------------------
 * Deterministic xorshift64* PRNG (for host-side engine RNG independent of
 * Lua's internal math.random implementation)
 * ------------------------------------------------------------------------- */

static inline uint64_t capi_rng_next(uint64_t *state) {
    uint64_t x = *state;
    x ^= x >> 12;
    x ^= x << 25;
    x ^= x >> 27;
    *state = x;
    return x * 2685821657736338717ULL;
}

/* -------------------------------------------------------------------------
 * Portable state creation & engine identification
 * ------------------------------------------------------------------------- */

static const uint64_t CAPI_KEY_A_K0 = 0x0102030405060708ULL;
static const uint64_t CAPI_KEY_A_K1 = 0x090a0b0c0d0e0f10ULL;
static const uint64_t CAPI_KEY_B_K0 = 0xdeadbeefcafebabeULL;
static const uint64_t CAPI_KEY_B_K1 = 0x1337c0defeedfaceULL;

typedef enum capi_run_mode {
    CAPI_MODE_SEED_A = 0,
    CAPI_MODE_SEED_B = 1,
    CAPI_MODE_GC_STRESS = 2
} capi_run_mode;

static inline const char *capi_engine_name(void) {
#if defined(HARNESS_LUAGEE)
    return "luagee-capi";
#elif defined(HARNESS_REF_LUAJIT)
    return "ref-luajit-joff";
#elif defined(HARNESS_REF_LUA51)
    return "ref-lua51";
#else
    return "unknown";
#endif
}

static lua_State *capi_create_state(
    capi_run_mode mode,
    uint64_t random_seed,
    uint64_t fuel_call,
    uint64_t fuel_tick,
    size_t mem_bytes,
    int open_all_libs
) {
    lua_State *L = NULL;
#ifdef HARNESS_LUAGEE
    luagee_Limits lim;
    luagee_default_limits(&lim);
    lim.fuel_per_call = fuel_call;
    lim.fuel_per_tick = fuel_tick;
    lim.memory = mem_bytes;
    lim.module_size = 4u * 1024u * 1024u;
    lim.scripts_size = 16u * 1024u * 1024u;
    lim.module_count = 1024u;
    lim.math_mode = LUAGEE_MATH_DETERMINISTIC;

    luagee_Keys keys;
    keys.hash_k0 = (mode == CAPI_MODE_SEED_B) ? CAPI_KEY_B_K0 : CAPI_KEY_A_K0;
    keys.hash_k1 = (mode == CAPI_MODE_SEED_B) ? CAPI_KEY_B_K1 : CAPI_KEY_A_K1;
    keys.random_seed = random_seed;

    L = luagee_newstate_with_limits(&lim, &keys);
    if (!L) {
        fprintf(stderr, "FATAL: luagee_newstate_with_limits returned NULL\n");
        exit(2);
    }
    /* Exercise live luagee_set_limits / luagee_set_keys round-trip. */
    CAPI_CHECK(luagee_set_limits(L, &lim) == 0);
    CAPI_CHECK(luagee_set_keys(L, &keys) == 0);
    if (open_all_libs) {
        luaL_openlibs(L);
    }
#else
    (void)mode;
    (void)random_seed;
    (void)fuel_call;
    (void)fuel_tick;
    (void)mem_bytes;
    L = luaL_newstate();
    if (!L) {
        fprintf(stderr, "FATAL: luaL_newstate returned NULL\n");
        exit(2);
    }
    if (open_all_libs) {
        luaL_openlibs(L);
    }
#ifdef HARNESS_REF_LUAJIT
    /* Enforce interpreter mode (-joff) for deterministic reference comparison. */
    if (open_all_libs) {
        if (luaL_dostring(L, "assert(jit and jit.off); jit.off()") != LUA_OK) {
            fprintf(stderr, "FATAL: jit.off() failed: %s\n", lua_tostring(L, -1));
            exit(2);
        }
    }
#endif
#endif
    return L;
}

static inline uint64_t capi_fuel_used(lua_State *L) {
#ifdef HARNESS_LUAGEE
    return luagee_fuel_used(L);
#else
    (void)L;
    return 0;
#endif
}

static inline size_t capi_memory_used(lua_State *L) {
#ifdef HARNESS_LUAGEE
    return luagee_memory_used(L);
#else
    (void)L;
    return 0;
#endif
}

static void capi_load_and_run_file(lua_State *L, const char *path) {
    if (luaL_loadfile(L, path) != LUA_OK) {
        fprintf(stderr, "FATAL: luaL_loadfile(%s) failed: %s\n", path, lua_tostring(L, -1));
        exit(1);
    }
    if (lua_pcall(L, 0, 0, 0) != LUA_OK) {
        fprintf(stderr, "FATAL: running %s failed: %s\n", path, lua_tostring(L, -1));
        exit(1);
    }
}

static void capi_join_path(char *out, size_t out_sz, const char *dir, const char *rel) {
    int n = snprintf(out, out_sz, "%s/%s", dir, rel);
    if (n < 0 || (size_t)n >= out_sz) {
        fprintf(stderr, "FATAL: path too long: %s/%s\n", dir, rel);
        exit(2);
    }
}

#endif /* LUAGEE_CAPI_COMMON_H */
